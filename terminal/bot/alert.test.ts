import {
  shouldAlert,
  formatAlert,
  formatPositionEvent,
  formatEntryProposed,
  formatEntryDecided,
  formatLaunchpadSurfaceDiscovered,
  proposalKeyboard,
} from "./telegram";
import assert from "node:assert";

// score at/above threshold alerts; below does not; non-score (verdict) does not.
assert.equal(shouldAlert({ score: 82 }, 75), true);
assert.equal(shouldAlert({ score: 40 }, 75), false);
assert.equal(shouldAlert({ passed: true }, 75), false);
assert.equal(shouldAlert({ passed: false }, 75), false);

// format contains the token and score
const msg = formatAlert({ token_address: "0xabc", score: 82 });
assert.ok(msg.includes("0xabc") && msg.includes("82"));

// pool_address present -> actionable chart link included
const withPool = formatAlert({ token_address: "0xabc", pool_address: "0xpool", score: 82 });
assert.ok(withPool.includes("dexscreener.com/robinhood/0xpool"));

// contract link always present when a token address exists
assert.ok(withPool.includes("blockscout.com/token/0xabc"));

// no pool_address -> no dangling/broken chart link, but contract link still present
const noPool = formatAlert({ token_address: "0xabc", score: 82 });
assert.ok(!noPool.includes("dexscreener") && noPool.includes("blockscout.com/token/0xabc"));

// higher scores get a hotter tier emoji
assert.ok(formatAlert({ token_address: "0xabc", score: 96 }).startsWith("🚀"));
assert.ok(formatAlert({ token_address: "0xabc", score: 75 }).startsWith("🟡"));

// structured signals render as an interpreted label, not just the raw number
const rich = formatAlert({
  token_address: "0xabc",
  score: 76,
  age_secs: 60,
  haircut_bps: 1,
  buyers_per_min: 110,
  buyer_count: 110,
  buy_sell_ratio: 9.2,
  top10_pct: 25.3,
  liquidity_growing: false,
  funding_resolved: false,
  pool_supply_pct_at_gate: 99,
});
assert.ok(rich.includes("checkpoint @ 60s"), "shows checkpoint timing");
assert.ok(rich.includes("Passed safety gate") && rich.includes("1bps"), "shows the haircut, not just that it passed");
assert.ok(rich.includes("very high") && rich.includes("110/min"), "labels velocity, doesn't just repeat the number");
assert.ok(rich.includes("strong buying"), "labels buy/sell pressure");
assert.ok(rich.includes("concentrated") && rich.includes("25.3%"), "labels concentration");
assert.ok(rich.includes("fully in pool"), "labels distribution");
// the critical fix: unresolved funding must read as a phase limitation, not
// as a bad finding about this specific token, and must NOT say "0 smart
// wallets" as if that were a measured fact about the token.
assert.ok(rich.includes("Phase 1") && rich.includes("not a mark against this token"));
assert.ok(!rich.includes("0 smart wallet"));

// when a signal is genuinely absent from the payload (e.g. the DB-poll
// fallback got an older row without the new columns backfilled), the line
// for it is omitted rather than rendered as misleading "0"/"false".
const sparse = formatAlert({ token_address: "0xabc", score: 82 });
assert.ok(!sparse.includes("Buyer velocity") && !sparse.includes("Buy pressure"));

// ---- position lifecycle events (M1) ----------------------------------------

const opened = formatPositionEvent({
  event: "position_opened",
  position_id: 7,
  token_address: "0xabc",
  mode: "paper",
  entry_price_weth: 1e-9,
  size_tokens: 1_000_000,
  size_weth_in: 0.02,
});
assert.ok(opened.includes("#7") && opened.includes("0xabc"), "opened shows id + token");
assert.ok(opened.includes("Paper position opened"), "paper mode is labelled Paper");

const openedLive = formatPositionEvent({
  event: "position_opened",
  position_id: 9,
  token_address: "0xlive",
  mode: "live",
  entry_price_weth: 1e-9,
  size_tokens: 1_000_000,
  size_weth_in: 0.02,
});
assert.ok(openedLive.includes("Live position opened"), "live mode must not say Paper");
assert.ok(!openedLive.includes("Paper position"), "live open must not say Paper");

const laddered = formatPositionEvent({
  event: "laddered",
  position_id: 7,
  token_address: "0xabc",
  stage: 1,
  sold_tokens: 250_000,
  weth_received: 0.04,
  reason: "tp_ladder",
});
assert.ok(laddered.includes("rung 1") && laddered.includes("0.0400"), "laddered shows rung + proceeds");

const rug = formatPositionEvent({
  event: "rug_triggered",
  position_id: 7,
  token_address: "0xabc",
  reason: "rug_liquidity",
});
assert.ok(rug.includes("Rug watcher") && rug.includes("liquidity pulled"), "rug labels the reason");

// a profitable exit reads green with a + sign; a loss reads red
const win = formatPositionEvent({
  event: "exited",
  position_id: 7,
  token_address: "0xabc",
  reason: "tp_ladder",
  weth_out: 0.05,
  size_weth_in: 0.02,
  pnl_weth: 0.03,
});
assert.ok(win.includes("✅") && win.includes("+0.0300 WETH"), "winning exit shows positive PnL");

const loss = formatPositionEvent({
  event: "exited",
  position_id: 8,
  token_address: "0xdef",
  reason: "stop_loss",
  weth_out: 0.012,
  size_weth_in: 0.02,
  pnl_weth: -0.008,
});
assert.ok(loss.includes("🔻") && loss.includes("-0.0080 WETH"), "losing exit shows negative PnL");
assert.ok(loss.includes("stop-loss"), "exit labels the close reason");

// admin force-close (2026-07-14): reads distinctly from every automated exit
// reason, so an operator scanning the alert feed can tell "I did this" apart
// from "the exit policy did this".
const forceClosed = formatPositionEvent({
  event: "exited",
  position_id: 11,
  token_address: "0xabc",
  reason: "manual_close",
  weth_out: 0.03,
  size_weth_in: 0.02,
  pnl_weth: 0.01,
});
assert.ok(forceClosed.includes("admin force-close"), "force-closed exit labels itself distinctly from an automated exit");

const orphanClosed = formatPositionEvent({
  event: "exited",
  position_id: 12,
  token_address: "0xabc",
  reason: "manual_force_close_orphaned",
  weth_out: 0,
  size_weth_in: 0.02,
  pnl_weth: -0.02,
});
assert.ok(
  orphanClosed.includes("orphaned") && orphanClosed.includes("not sold"),
  "orphaned force-close makes clear nothing was actually sold on-chain",
);

// ---- V4-tagged lifecycle events (legacy tags; live V4 uses position_opened) -
// Labels must not claim "paper only" / "no live entry path".

const v4Opened = formatPositionEvent({
  event: "v4_position_opened",
  position_id: 3,
  token_address: "0xv4tok",
  entry_price_weth: 1e-9,
  size_tokens: 500_000,
  size_weth_in: 0.01,
});
assert.ok(v4Opened.includes("V4 position opened") && v4Opened.includes("#3") && v4Opened.includes("0xv4tok"));
assert.ok(!v4Opened.toLowerCase().includes("paper"), "v4 open must not say paper");
assert.ok(!v4Opened.includes("no live entry path"), "v4 open must not claim no live path");

const v4Laddered = formatPositionEvent({
  event: "v4_laddered",
  position_id: 3,
  token_address: "0xv4tok",
  stage: 1,
  sold_tokens: 125_000,
  weth_received: 0.02,
  reason: "tp_ladder",
});
assert.ok(v4Laddered.includes("V4 TP ladder rung 1") && v4Laddered.includes("0.0200"));

const v4Rug = formatPositionEvent({
  event: "v4_rug_triggered",
  position_id: 3,
  token_address: "0xv4tok",
  reason: "rug_sim",
});
assert.ok(v4Rug.includes("V4 rug watcher") && v4Rug.includes("🚨"));

const v4Win = formatPositionEvent({
  event: "v4_exited",
  position_id: 3,
  token_address: "0xv4tok",
  reason: "tp_ladder",
  weth_out: 0.015,
  size_weth_in: 0.01,
  pnl_weth: 0.005,
});
assert.ok(v4Win.includes("V4 position closed") && v4Win.includes("✅") && v4Win.includes("+0.0050 WETH"));
assert.ok(!v4Win.toLowerCase().includes("paper"), "v4 close must not say paper");

// ---- confirmation add + confirm mode (M4 Tasks 4.2/4.4) --------------------

const added = formatPositionEvent({
  event: "confirm_add",
  position_id: 7,
  token_address: "0xabc",
  added_weth: 0.02,
  new_size_weth_in: 0.04,
  new_size_tokens: 1_400_000,
});
assert.ok(added.includes("Confirmation add") && added.includes("0xabc"), "confirm_add shows label + token");
assert.ok(added.includes("0.0200") && added.includes("0.0400"), "confirm_add shows added + new-total WETH");

const proposed = formatEntryProposed({
  event: "entry_proposed",
  position_id: 0,
  token_address: "0xdef",
  pending_id: 42,
  score: 63,
  funding_sources: 4,
  size_weth: 0.02,
});
assert.ok(proposed.includes("#42") && proposed.includes("0xdef"), "proposal shows pending id + token");
assert.ok(proposed.includes("63") && proposed.includes("4 funding source"), "proposal shows score + funding sources");
assert.ok(proposed.includes("0.0200"), "proposal shows the size");

const kb = proposalKeyboard(42);
const kbJson = JSON.stringify(kb);
assert.ok(kbJson.includes("approve:42") && kbJson.includes("reject:42"), "keyboard callback data carries the pending id");

const approvedMsg = formatEntryDecided({
  event: "entry_decided",
  position_id: 9,
  token_address: "0xdef",
  pending_id: 42,
  approved: true,
});
assert.ok(approvedMsg.includes("approved") && approvedMsg.includes("#9"), "approval message shows the new position id");

const rejectedMsg = formatEntryDecided({
  event: "entry_decided",
  position_id: 0,
  token_address: "0xdef",
  pending_id: 43,
  approved: false,
});
assert.ok(rejectedMsg.includes("rejected") && rejectedMsg.includes("#43"), "rejection message shows the proposal id");

const launchpadAlert = formatLaunchpadSurfaceDiscovered({
  event: "launchpad_surface_discovered",
  family_hash: "0xfam",
  tx_to: "0x32e8d5b0b8643dc002864a2f5e4481e59eb714cb",
  selector: "0x06501a6a",
  unlocker: "0x91d032555cb90a8b2792eeab5f192c41a6a647ef",
  hooks: ["0xf295127365a2c3055fdfba01b0596da56dcfa444"],
  example_tx: "0x92461b2b",
  gate_state: "confirmed",
});
assert.ok(launchpadAlert.includes("LAUNCHPAD ALERT"), "launchpad alert is labelled");
assert.ok(launchpadAlert.includes("gated miss"), "launchpad alert names a gated miss, not an adapter backlog");
assert.ok(launchpadAlert.includes("0x06501a6a"), "launchpad alert names selector");
assert.ok(launchpadAlert.includes("0x91d032555cb90a8b2792eeab5f192c41a6a647ef"), "launchpad alert names unlocker");
assert.ok(launchpadAlert.includes("0x32e8d5b0b8643dc002864a2f5e4481e59eb714cb"), "launchpad alert names router");
assert.ok(launchpadAlert.includes("0x92461b2b"), "launchpad alert names example tx");

console.log("alert helper checks passed");
