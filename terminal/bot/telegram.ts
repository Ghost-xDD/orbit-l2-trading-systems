import { Bot, InlineKeyboard } from "grammy";
import WebSocket from "ws";
import { fileURLToPath } from "url";
import { db } from "../lib/db";

export type RadarEvent = {
  token_address?: string;
  pool_address?: string;
  score?: number;
  explanation?: string;
  passed?: boolean;
  age_secs?: number;
  buyers_per_min?: number;
  buyer_count?: number;
  buy_sell_ratio?: number;
  top10_pct?: number;
  liquidity_growing?: boolean;
  funding_resolved?: boolean;
  pool_supply_pct_at_gate?: number;
  haircut_bps?: number;
};

/** Alert only on score events at/above the threshold. */
export function shouldAlert(ev: RadarEvent, minScore: number): boolean {
  return typeof ev.score === "number" && ev.score >= minScore;
}

/**
 * Trading-layer events broadcast by `radar-core`'s execution engine (M1).
 * Distinguished from score/verdict/launch messages by the `event` tag (those
 * carry no such field). See `core/src/execution/mod.rs::PositionEvent`.
 */
export type PositionEvent = {
  event:
    | "position_opened"
    | "laddered"
    | "rug_triggered"
    | "exited"
    | "confirm_add"
    | "entry_proposed"
    | "entry_decided"
    // Legacy V4-tagged lifecycle events (pre live-first shared manager).
    // Live V4 now broadcasts `position_opened` / `exited` with `mode: "live"`;
    // these tags remain for any in-flight consumers / historical alerts.
    | "v4_position_opened"
    | "v4_laddered"
    | "v4_rug_triggered"
    | "v4_exited"
    // First sighting of a gated launchpad miss (detection inventory).
    | "launchpad_surface_discovered";
  // Absent on launchpad_surface_discovered (no position yet).
  position_id?: number;
  token_address?: string;
  mode?: string;
  entry_price_weth?: number;
  size_tokens?: number;
  size_weth_in?: number;
  stage?: number;
  sold_tokens?: number;
  weth_received?: number;
  reason?: string;
  weth_out?: number;
  pnl_weth?: number;
  // confirm_add (M4 Task 4.2)
  added_tokens?: number;
  added_weth?: number;
  new_size_tokens?: number;
  new_size_weth_in?: number;
  // entry_proposed / entry_decided (M4 Task 4.4, confirm mode)
  pending_id?: number;
  score?: number;
  funding_sources?: number;
  size_weth?: number;
  approved?: boolean;
  // entry_proposed only (B2, 2026-07-26 plan): set for a copytrade-sourced
  // proposal, absent for a scanner-sourced one.
  leader?: string;
  // launchpad_surface_discovered
  family_hash?: string;
  tx_to?: string;
  selector?: string;
  unlocker?: string | null;
  hooks?: string[];
  example_tx?: string;
  gate_state?: string;
};

const CLOSE_REASON_LABEL: Record<string, string> = {
  tp_ladder: "take-profit ladder",
  trailing: "trailing stop",
  stop_loss: "stop-loss",
  rug_sim: "🚨 rug (sell sim failed)",
  rug_liquidity: "🚨 rug (liquidity pulled)",
  time_decay: "time decay (max hold)",
  kill: "🛑 kill switch",
  manual: "manual",
  manual_close: "🔧 admin force-close",
  exit_unsellable: "⚠️ unsellable (bounded give-up)",
  manual_force_close_orphaned: "🔧 admin force-close (orphaned, not sold)",
  invalid_route: "🔧 closed as invalid (route named the wrong pool)",
};

/**
 * Token amounts for display. `toLocaleString()` rounds to whole numbers by
 * default, so any amount below 0.5 rendered as a flat "0" — which is how a V4
 * dust fill holding 3.05e-11 of the wrong token was reported as "0 tokens"
 * and read as an uninteresting empty fill (see `docs/BUGS.md` #10). Small
 * amounts now keep enough significant digits to be recognizably wrong.
 */

function positionModeLabel(mode: string | undefined): string {
  return mode === "live" ? "Live" : "Paper";
}
function formatTokens(amount: number | undefined): string {
  const n = amount ?? 0;
  if (n === 0) return "0";
  const abs = Math.abs(n);
  if (abs >= 1) return n.toLocaleString(undefined, { maximumFractionDigits: 2 });
  // Below 1e-6 the exponent carries the information; a fixed-point string here
  // would be an unreadable run of zeros.
  return abs < 1e-6 ? n.toExponential(3) : n.toPrecision(3);
}

/** Human-readable Telegram message (HTML) for a position lifecycle event. */
export function formatPositionEvent(ev: PositionEvent): string {
  const short = `<code>${escapeHtml(ev.token_address ?? "")}</code>`;
  const tag = `#${ev.position_id ?? "?"}`;
  switch (ev.event) {
    case "position_opened":
      return [
        `🟦 <b>${positionModeLabel(ev.mode)} position opened</b> ${tag}`,
        short,
        `Size: ${(ev.size_weth_in ?? 0).toFixed(4)} WETH → ${formatTokens(ev.size_tokens)} tokens`,
      ].join("\n");
    case "laddered":
      return [
        `🟢 <b>TP ladder rung ${ev.stage}</b> ${tag}`,
        short,
        `Sold ${formatTokens(ev.sold_tokens)} tokens for ${(ev.weth_received ?? 0).toFixed(4)} WETH`,
      ].join("\n");
    case "rug_triggered":
      return [
        `🚨 <b>Rug watcher tripped</b> ${tag}`,
        short,
        `Reason: ${CLOSE_REASON_LABEL[ev.reason ?? ""] ?? ev.reason}`,
        `Exiting now.`,
      ].join("\n");
    case "exited": {
      const pnl = ev.pnl_weth ?? 0;
      const pnlPct = ev.size_weth_in ? (pnl / ev.size_weth_in) * 100 : 0;
      const emoji = pnl >= 0 ? "✅" : "🔻";
      return [
        `${emoji} <b>Position closed</b> ${tag}`,
        short,
        `Reason: ${CLOSE_REASON_LABEL[ev.reason ?? ""] ?? ev.reason}`,
        `PnL: <b>${pnl >= 0 ? "+" : ""}${pnl.toFixed(4)} WETH</b> (${pnlPct >= 0 ? "+" : ""}${pnlPct.toFixed(1)}%)`,
        `In ${(ev.size_weth_in ?? 0).toFixed(4)} → out ${(ev.weth_out ?? 0).toFixed(4)} WETH`,
      ].join("\n");
    }
    case "confirm_add":
      return [
        `🔵 <b>Confirmation add</b> ${tag}`,
        short,
        `Added ${(ev.added_weth ?? 0).toFixed(4)} WETH → new total ${(ev.new_size_weth_in ?? 0).toFixed(4)} WETH / ${formatTokens(ev.new_size_tokens)} tokens`,
      ].join("\n");
    // entry_proposed / entry_decided / launchpad discovery are formatted by
    // dedicated functions below (proposal needs a keyboard; discovery is not
    // a position lifecycle event).
    case "entry_proposed":
    case "entry_decided":
    case "launchpad_surface_discovered":
      return "";
    case "v4_position_opened":
      return [
        `🟪 <b>V4 position opened</b> ${tag}`,
        short,
        `Size: ${(ev.size_weth_in ?? 0).toFixed(4)} WETH → ${formatTokens(ev.size_tokens)} tokens`,
      ].join("\n");
    case "v4_laddered":
      return [
        `🟢 <b>V4 TP ladder rung ${ev.stage}</b> ${tag}`,
        short,
        `Sold ${formatTokens(ev.sold_tokens)} tokens for ${(ev.weth_received ?? 0).toFixed(4)} WETH`,
      ].join("\n");
    case "v4_rug_triggered":
      return [
        `🚨 <b>V4 rug watcher tripped</b> ${tag}`,
        short,
        `Reason: ${CLOSE_REASON_LABEL[ev.reason ?? ""] ?? ev.reason}`,
        `Exiting now.`,
      ].join("\n");
    case "v4_exited": {
      const pnl = ev.pnl_weth ?? 0;
      const pnlPct = ev.size_weth_in ? (pnl / ev.size_weth_in) * 100 : 0;
      const emoji = pnl >= 0 ? "✅" : "🔻";
      return [
        `${emoji} <b>V4 position closed</b> ${tag}`,
        short,
        `Reason: ${CLOSE_REASON_LABEL[ev.reason ?? ""] ?? ev.reason}`,
        `PnL: <b>${pnl >= 0 ? "+" : ""}${pnl.toFixed(4)} WETH</b> (${pnlPct >= 0 ? "+" : ""}${pnlPct.toFixed(1)}%)`,
        `In ${(ev.size_weth_in ?? 0).toFixed(4)} → out ${(ev.weth_out ?? 0).toFixed(4)} WETH`,
      ].join("\n");
    }
  }
}

/** Human-readable Telegram message for a confirm-mode entry proposal (Task
 * 4.4; leader line added by B2, 2026-07-26 plan). */
export function formatEntryProposed(ev: PositionEvent): string {
  const lines = [
    `🟠 <b>Entry proposed</b> — awaiting approval #${ev.pending_id}`,
    `<code>${escapeHtml(ev.token_address ?? "")}</code>`,
    ev.leader
      ? `Copytrade leader: <code>${escapeHtml(ev.leader)}</code>`
      : `Score: <b>${ev.score ?? "?"}</b>${ev.funding_sources != null ? ` · ${ev.funding_sources} funding source(s)` : ""}`,
    `Size: ${(ev.size_weth ?? 0).toFixed(4)} WETH`,
  ];
  return lines.join("\n");
}

/** The one-tap approve/reject keyboard attached to a proposal message. */
export function proposalKeyboard(pendingId: number): InlineKeyboard {
  return new InlineKeyboard()
    .text("✅ Approve", `approve:${pendingId}`)
    .text("❌ Reject", `reject:${pendingId}`);
}

/** Human-readable Telegram message for a confirm-mode decision (Task 4.4). */
export function formatEntryDecided(ev: PositionEvent): string {
  const short = `<code>${escapeHtml(ev.token_address ?? "")}</code>`;
  if (ev.approved) {
    return [
      `✅ <b>Entry approved</b> — proposal #${ev.pending_id}`,
      short,
      `Opened as position #${ev.position_id}.`,
    ].join("\n");
  }
  return [`❌ <b>Entry rejected</b> — proposal #${ev.pending_id}`, short].join("\n");
}

/** Telegram alert for a newly discovered gated launchpad miss. Names the
 * router, selector, unlocker, and example tx for the gated-miss inventory.
 * This family's buy entrypoint is not adapter-callable. */
export function formatLaunchpadSurfaceDiscovered(ev: PositionEvent): string {
  const unlocker = ev.unlocker
    ? `<code>${escapeHtml(ev.unlocker)}</code>`
    : "<i>none</i>";
  const hooks =
    ev.hooks && ev.hooks.length > 0
      ? ev.hooks.map((h) => `<code>${escapeHtml(h)}</code>`).join(", ")
      : "<i>none</i>";
  return [
    `🚨 <b>LAUNCHPAD ALERT</b> — new gated miss (not adapter-callable)`,
    `Family: <code>${escapeHtml(ev.family_hash ?? "")}</code>`,
    `Router (tx.to): <code>${escapeHtml(ev.tx_to ?? "")}</code>`,
    `Selector: <code>${escapeHtml(ev.selector ?? "")}</code>`,
    `Unlocker: ${unlocker}`,
    `Hooks: ${hooks}`,
    `Gate: <code>${escapeHtml(ev.gate_state ?? "")}</code>`,
    `Example tx: <code>${escapeHtml(ev.example_tx ?? "")}</code>`,
  ].join("\n");
}

function escapeHtml(s: string): string {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

/** Tier emoji so a glance at the chat list ranks alerts without opening them. */
function tierEmoji(score: number): string {
  if (score >= 95) return "🚀";
  if (score >= 90) return "🔥";
  if (score >= 85) return "🟢";
  return "🟡";
}

const DEXSCREENER_CHAIN_SLUG = "robinhood";
const BLOCKSCOUT_BASE = "https://robinhoodchain.blockscout.com";

// Thresholds mirror the ones `scoring::score_token` actually uses for credit
// (velocity's 40/min full-credit cap, pressure's 2.5x cap, concentration's
// 30%-for-zero-credit floor, distribution's 25-70% ramp) so a label here
// never contradicts the score it's explaining.
function velocityLabel(perMin: number): string {
  if (perMin >= 40) return "🔥 very high";
  if (perMin >= 20) return "high";
  if (perMin >= 8) return "moderate";
  return "low";
}
function pressureLabel(ratio: number): string {
  if (ratio >= 2.5) return "🔥 strong buying";
  if (ratio >= 1.2) return "buy-leaning";
  if (ratio >= 0.8) return "balanced";
  return "⚠️ sell-heavy";
}
function concentrationLabel(top10Pct: number): string {
  if (top10Pct < 10) return "well distributed";
  if (top10Pct < 20) return "moderate";
  if (top10Pct < 30) return "concentrated";
  return "⚠️ highly concentrated";
}
function distributionLabel(poolPct: number): string {
  if (poolPct >= 70) return "✅ fully in pool";
  if (poolPct >= 45) return "well in pool";
  return "moderate"; // never below 25% — the gate would have rejected it
}

/**
 * Format the Telegram message (HTML parse mode) for a qualifying score
 * event. Two things a raw metrics dump doesn't give you, that this does:
 *  1. An interpretation per signal (label, not just the number) so you don't
 *     have to know the scorer's internal thresholds to tell good from bad.
 *  2. An explicit split between "measured and weak" and "not measured in
 *     this phase at all" — funding-source and smart-wallet detection are
 *     unwired for every token right now (see `scoring::ATTAINABLE_MAX`), so
 *     showing them as if they were a finding about *this* token would be
 *     actively misleading, not just uninformative.
 */
export function formatAlert(ev: RadarEvent): string {
  const score = ev.score ?? 0;
  const token = ev.token_address ?? "";
  const pool = ev.pool_address;
  const lines = [
    `${tierEmoji(score)} <b>Score ${score}</b>${ev.age_secs != null ? ` · checkpoint @ ${ev.age_secs}s` : ""}`,
    `<code>${escapeHtml(token)}</code>`,
    "",
  ];

  if (ev.haircut_bps != null) {
    lines.push(`✅ Passed safety gate — ${ev.haircut_bps}bps sim haircut`);
  }
  if (ev.buyers_per_min != null) {
    lines.push(
      `Buyer velocity: <b>${velocityLabel(ev.buyers_per_min)}</b> (${ev.buyers_per_min.toFixed(0)}/min, ${ev.buyer_count ?? "?"} so far)`,
    );
  }
  if (ev.buy_sell_ratio != null) {
    lines.push(`Buy pressure: <b>${pressureLabel(ev.buy_sell_ratio)}</b> (${ev.buy_sell_ratio.toFixed(1)}x buys:sells)`);
  }
  if (ev.top10_pct != null) {
    lines.push(`Concentration: <b>${concentrationLabel(ev.top10_pct)}</b> (top10 hold ${ev.top10_pct.toFixed(1)}%)`);
  }
  if (ev.liquidity_growing != null) {
    lines.push(`Liquidity: ${ev.liquidity_growing ? "growing ✅" : "flat/falling since gate"}`);
  }
  if (ev.pool_supply_pct_at_gate != null) {
    lines.push(`Distribution: <b>${distributionLabel(ev.pool_supply_pct_at_gate)}</b> (${ev.pool_supply_pct_at_gate}% of supply in pool at launch)`);
  }
  if (ev.funding_resolved === false) {
    lines.push("ℹ️ Funding-source &amp; smart-wallet checks aren't live in Phase 1 — not a mark against this token.");
  }

  const links: string[] = [];
  if (pool) {
    links.push(`<a href="https://dexscreener.com/${DEXSCREENER_CHAIN_SLUG}/${pool}">📈 Chart</a>`);
  }
  if (token) {
    links.push(`<a href="${BLOCKSCOUT_BASE}/token/${token}">🔍 Contract</a>`);
  }
  if (links.length > 0) {
    lines.push("", links.join("  ·  "));
  }
  return lines.join("\n");
}

function main() {
  const token = process.env.TELEGRAM_TOKEN;
  if (!token) {
    console.error("TELEGRAM_TOKEN not set; bot not started.");
    return;
  }
  const chatId = process.env.TELEGRAM_CHAT_ID!;
  const coreWs = process.env.CORE_WS ?? "ws://127.0.0.1:8080/ws";
  // The core's REST base, derived from the WS URL (ws://host/ws → http://host)
  // unless overridden. Used by the control commands below.
  const coreHttp =
    process.env.CORE_HTTP ?? coreWs.replace(/^ws/, "http").replace(/\/ws$/, "");
  const minScore = Number(process.env.ALERT_MIN_SCORE ?? "75");
  // Bearer token for every `/control/*` + `/wallet/balance` call — required
  // once the core has `RADAR_ADMIN_TOKEN` set (empty here means "send no
  // header", which only works while the core itself has no token configured
  // either; see `server::token_authorized`'s fail-open-when-unset doc
  // comment on the core side).
  const adminToken = process.env.RADAR_ADMIN_TOKEN ?? "";

  const bot = new Bot(token);
  bot.command("status", (ctx) => ctx.reply("radar online"));

  // ---- Execution control commands (M1 Task 1.5) ----------------------------
  async function controlPost(path: string, body: unknown): Promise<string> {
    const res = await fetch(`${coreHttp}${path}`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        ...(adminToken ? { authorization: `Bearer ${adminToken}` } : {}),
      },
      body: JSON.stringify(body),
    });
    const text = await res.text();
    if (!res.ok) throw new Error(`${res.status}: ${text}`);
    return text;
  }

  bot.command("kill", async (ctx) => {
    try {
      await controlPost("/control/kill", { killed: true });
      await ctx.reply("🛑 Kill switch ENGAGED — entries halted, open positions being managed to exit.");
    } catch (e) {
      await ctx.reply(`kill failed: ${e instanceof Error ? e.message : String(e)}`);
    }
  });

  bot.command("resume", async (ctx) => {
    try {
      await controlPost("/control/kill", { killed: false });
      await ctx.reply("▶️ Kill switch released.");
    } catch (e) {
      await ctx.reply(`resume failed: ${e instanceof Error ? e.message : String(e)}`);
    }
  });

  // ---- Admin force-close: get out of one stuck/unwanted position now -------
  bot.command("forceclose", async (ctx) => {
    const arg = ctx.match?.trim();
    const positionId = arg ? Number(arg) : NaN;
    if (!arg || !Number.isInteger(positionId)) {
      await ctx.reply("usage: /forceclose <position_id>  (see /positions for open ids)");
      return;
    }
    try {
      const text = await controlPost("/control/force-close", { position_id: positionId });
      const body = JSON.parse(text) as { status: string; weth_out?: number; pnl_weth?: number };
      switch (body.status) {
        case "closed":
          await ctx.reply(
            `✅ Position #${positionId} force-closed. weth_out=${(body.weth_out ?? 0).toFixed(4)}, pnl=${(body.pnl_weth ?? 0).toFixed(4)} WETH`,
          );
          break;
        case "gave_up":
          await ctx.reply(`⚠️ Position #${positionId} unsellable even at the widest slippage rung — closed dirty (tokens remain in the swapper).`);
          break;
        case "closed_orphaned":
          await ctx.reply(`🔧 Position #${positionId} had no running manager — closed directly (nothing was sold on-chain).`);
          break;
        case "still_trying":
          await ctx.reply(`⏳ Force-close sent for #${positionId}; still retrying in the background (it keeps trying for up to 2 more minutes) — check /positions shortly.`);
          break;
        default:
          await ctx.reply(`Force-close response: ${text}`);
      }
    } catch (e) {
      await ctx.reply(`force-close failed: ${e instanceof Error ? e.message : String(e)}`);
    }
  });

  // ---- Confirm mode (Task 4.4): one-tap approve/reject ----------------------
  // Track each proposal's message so the buttons can be removed once decided
  // (by this tap or, just as likely, a decision made another way — e.g. the
  // proposal going stale and auto-rejecting on a late approve attempt).
  const proposalMessages = new Map<number, number>(); // pending_id -> message_id

  bot.on("callback_query:data", async (ctx) => {
    const data = ctx.callbackQuery.data ?? "";
    const [action, idStr] = data.split(":");
    if ((action !== "approve" && action !== "reject") || !idStr) {
      await ctx.answerCallbackQuery();
      return;
    }
    const pendingId = Number(idStr);
    try {
      await controlPost(action === "approve" ? "/control/approve" : "/control/reject", { id: pendingId });
      await ctx.answerCallbackQuery({ text: action === "approve" ? "Approved" : "Rejected" });
      // The EntryDecided broadcast (below) sends the confirmation message and
      // strips these buttons; nothing further to do here on success.
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      await ctx.answerCallbackQuery({ text: `Failed: ${msg}`, show_alert: true });
    }
  });

  bot.command("mode", async (ctx) => {
    const arg = ctx.match?.trim().toLowerCase();
    if (!arg || !["paper", "confirm", "auto"].includes(arg)) {
      await ctx.reply("usage: /mode paper|confirm|auto");
      return;
    }
    try {
      await controlPost("/control/mode", { mode: arg });
      await ctx.reply(`mode set to <b>${arg}</b>`, { parse_mode: "HTML" });
    } catch (e) {
      await ctx.reply(`mode change failed: ${e instanceof Error ? e.message : String(e)}`);
    }
  });

  // `/positions` reads the DB directly (its own durable source of truth),
  // mirroring the score-poll fallback's philosophy — no dependence on the WS.
  bot.command("positions", async (ctx) => {
    try {
      const { rows } = await db.query<{
        id: number;
        token_address: string;
        state: string;
        ladder_stage: number;
        size_weth_in: number;
        weth_out: number;
      }      >(
        // `route_venue <> 'v4'` keeps this command's scope unchanged —
        // V4 positions use `/v4positions` below.
        `SELECT id, token_address, state, ladder_stage,
                size_weth_in::float8 AS size_weth_in, weth_out::float8 AS weth_out
         FROM positions WHERE state <> 'closed' AND route_venue <> 'v4' ORDER BY id`,
      );
      if (rows.length === 0) {
        await ctx.reply("No open positions.");
        return;
      }
      const lines = rows.map(
        (r) =>
          `#${r.id} <code>${escapeHtml(r.token_address)}</code> — ${r.state}, rung ${r.ladder_stage}, in ${r.size_weth_in.toFixed(4)} / out ${r.weth_out.toFixed(4)} WETH`,
      );
      await ctx.reply(`<b>Open positions (${rows.length})</b>\n${lines.join("\n")}`, { parse_mode: "HTML" });
    } catch (e) {
      await ctx.reply(`positions query failed: ${e instanceof Error ? e.message : String(e)}`);
    }
  });

  // `/v4positions` — shared `positions` rows with `route_venue = 'v4'`
  // (paper historical + live after Phase 1+2). Kept separate from
  // `/positions` so V4 custody stays easy to scan.
  bot.command("v4positions", async (ctx) => {
    try {
      const { rows } = await db.query<{
        id: number;
        token_address: string;
        mode: string;
        state: string;
        ladder_stage: number;
        size_weth_in: number;
        weth_out: number;
        entry_price_weth: number;
        peak_price_weth: number | null;
      }>(
        `SELECT id, token_address, mode, state, ladder_stage,
                size_weth_in::float8 AS size_weth_in, weth_out::float8 AS weth_out,
                entry_price_weth::float8 AS entry_price_weth,
                peak_price_weth::float8 AS peak_price_weth
         FROM positions WHERE route_venue = 'v4' AND state <> 'closed' ORDER BY id`,
      );
      if (rows.length === 0) {
        await ctx.reply("No open V4 positions.");
        return;
      }
      const lines = rows.map((r) => {
        const peak = r.peak_price_weth ?? r.entry_price_weth;
        const upPct = r.entry_price_weth > 0 ? ((peak / r.entry_price_weth - 1) * 100).toFixed(1) : "0.0";
        return `#${r.id} [${r.mode}] <code>${escapeHtml(r.token_address)}</code> — ${r.state}, rung ${r.ladder_stage}, in ${r.size_weth_in.toFixed(4)} / out ${r.weth_out.toFixed(4)} WETH (peak +${upPct}%)`;
      });
      await ctx.reply(
        `<b>Open V4 positions (${rows.length})</b>\n${lines.join("\n")}`,
        { parse_mode: "HTML" },
      );
    } catch (e) {
      await ctx.reply(`v4positions query failed: ${e instanceof Error ? e.message : String(e)}`);
    }
  });

  // A launch runs 4 scoring checkpoints over its first 300s (see
  // pipeline::run). Without this, a token sitting above threshold for
  // multiple checkpoints would re-alert as a brand-new message each time.
  // Instead: send once per token, then edit that same message in place as
  // later checkpoints refine the score — one message per token, always
  // showing the latest read.
  const sentMessages = new Map<string, number>();

  async function handleScoreEvent(ev: RadarEvent) {
    if (!shouldAlert(ev, minScore) || !ev.token_address) return;
    const text = formatAlert(ev);
    const existing = sentMessages.get(ev.token_address);
    try {
      if (existing) {
        await bot.api.editMessageText(chatId, existing, text, { parse_mode: "HTML" });
      } else {
        const sent = await bot.api.sendMessage(chatId, text, { parse_mode: "HTML" });
        sentMessages.set(ev.token_address, sent.message_id);
      }
    } catch (e) {
      // Telegram 400s when editing to identical content (score unchanged
      // since the last checkpoint, e.g. the WS delivered it and the DB
      // poll below is redundantly re-processing the same row) — expected
      // and harmless, so swallow only that case; anything else is worth
      // logging.
      const msg = e instanceof Error ? e.message : String(e);
      if (!msg.includes("message is not modified")) {
        console.error("telegram send/edit failed:", e);
      }
    }
  }

  async function handlePositionEvent(ev: PositionEvent) {
    try {
      if (ev.event === "entry_proposed") {
        const sent = await bot.api.sendMessage(chatId, formatEntryProposed(ev), {
          parse_mode: "HTML",
          reply_markup: proposalKeyboard(ev.pending_id ?? 0),
        });
        if (ev.pending_id != null) proposalMessages.set(ev.pending_id, sent.message_id);
        return;
      }
      if (ev.event === "entry_decided") {
        const msgId = ev.pending_id != null ? proposalMessages.get(ev.pending_id) : undefined;
        if (msgId != null) {
          // Best-effort: strip the buttons off the original proposal so a
          // second tap can't double-fire (the server already guards this
          // atomically, but the UI shouldn't invite it).
          await bot.api.editMessageReplyMarkup(chatId, msgId).catch(() => {});
          proposalMessages.delete(ev.pending_id!);
        }
        await bot.api.sendMessage(chatId, formatEntryDecided(ev), { parse_mode: "HTML" });
        return;
      }
      if (ev.event === "launchpad_surface_discovered") {
        await bot.api.sendMessage(chatId, formatLaunchpadSurfaceDiscovered(ev), {
          parse_mode: "HTML",
        });
        return;
      }
      await bot.api.sendMessage(chatId, formatPositionEvent(ev), { parse_mode: "HTML" });
    } catch (e) {
      console.error("telegram position event send failed:", e);
    }
  }

  function connect() {
    const ws = new WebSocket(coreWs);
    ws.on("message", (data: WebSocket.RawData) => {
      let ev: RadarEvent & Partial<PositionEvent>;
      try {
        ev = JSON.parse(data.toString());
      } catch {
        return;
      }
      // Trading-layer events carry an `event` tag; score events don't.
      if (typeof ev.event === "string") {
        void handlePositionEvent(ev as PositionEvent);
        return;
      }
      void handleScoreEvent(ev);
      // Rejections (ev.passed === false) are quiet by default in Phase 1.
    });
    ws.on("close", () => setTimeout(connect, 1000));
    ws.on("error", () => ws.close());
  }

  // The WS broadcast (`connect`, above) is the fast path but is a bare,
  // unbuffered tokio::broadcast — if this process's socket isn't connected
  // at the exact instant `radar-core` sends (a reconnect window, a burst of
  // near-simultaneous checkpoints, anything), that event is gone forever
  // with no error on either side to catch it (confirmed live: a score row
  // landed cleanly in Postgres with no gap in its id sequence, but the WS
  // alert for it never fired). Postgres is the durable source of truth
  // (every score is persisted there regardless of who's listening on the
  // WS), so poll it as a safety net: anything the WS delivered will just
  // redundantly no-op here (same token → same message → edit finds nothing
  // changed), and anything it dropped gets caught within one poll interval.
  let lastSeenScoreId = 0;
  async function pollMissedScores() {
    try {
      const { rows } = await db.query<
        RadarEvent & { id: number }
      >(
        `SELECT s.id, s.token_address, l.pool_address, s.score, s.explanation,
                s.age_secs, s.buyers_per_min, s.buyer_count, s.buy_sell_ratio,
                s.top10_pct::float8 AS top10_pct, s.liquidity_growing, s.funding_resolved,
                s.pool_supply_pct_at_gate, s.haircut_bps
         FROM scores s JOIN launches l ON l.token_address = s.token_address
         WHERE s.id > $1 AND s.score >= $2
         ORDER BY s.id ASC`,
        [lastSeenScoreId, minScore],
      );
      for (const row of rows) {
        await handleScoreEvent(row);
        lastSeenScoreId = row.id;
      }
    } catch (e) {
      console.error("score poll failed:", e);
    }
  }

  (async () => {
    // Start the cursor at "now" — like the WS path, this bot alerts on
    // what happens while it's running, not retroactively on startup.
    const { rows } = await db.query<{ max: number | null }>("SELECT MAX(id) AS max FROM scores");
    lastSeenScoreId = rows[0]?.max ?? 0;
    setInterval(pollMissedScores, 15_000);

    connect();
    bot.start();
  })();
}

// Only run when executed directly (not when imported by tests).
// Under tsx/node ESM, import.meta.url vs process.argv[1] is the reliable check.
if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main();
}
