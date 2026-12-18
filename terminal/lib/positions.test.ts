import assert from "node:assert/strict";
import test from "node:test";
import { liveUnrealizedPnl, positionPnl, positionStateLabel } from "./positions";

test("positionPnl returns realized PnL for closed positions", () => {
  assert.equal(positionPnl({ state: "closed", size_weth_in: 0.02, weth_out: 0.035 }), 0.015);
});

test("positionPnl returns null while a position remains open", () => {
  assert.equal(positionPnl({ state: "open", size_weth_in: 0.02, weth_out: 0 }), null);
});

test("positionPnl subtracts gas for closed live positions", () => {
  assert.equal(
    positionPnl({ state: "closed", size_weth_in: 0.02, weth_out: 0.035, gas_weth_total: 0.001 }),
    0.014,
  );
});

test("positionPnl treats a missing gas_weth_total as zero (paper positions)", () => {
  assert.equal(
    positionPnl({ state: "closed", size_weth_in: 0.02, weth_out: 0.035, gas_weth_total: undefined }),
    0.015,
  );
});

test("positionStateLabel distinguishes active, exiting, and closed positions", () => {
  assert.deepEqual(positionStateLabel("open"), { label: "Active", tone: "green" });
  assert.deepEqual(positionStateLabel("exiting"), { label: "Exiting", tone: "yellow" });
  assert.deepEqual(positionStateLabel("closed"), { label: "Closed", tone: "muted" });
});

test("liveUnrealizedPnl marks remaining tokens at the live price plus any realized proceeds", () => {
  // 1000 tokens still held, current price 0.00005 WETH/token => 0.05 WETH mark,
  // no partial sells yet, cost basis 0.02 WETH in.
  assert.equal(
    liveUnrealizedPnl({ state: "open", size_tokens: 1000, size_weth_in: 0.02, weth_out: 0 }, 0.00005),
    0.03,
  );
});

test("liveUnrealizedPnl includes prior partial-sell proceeds for an exiting position", () => {
  assert.equal(
    liveUnrealizedPnl(
      { state: "exiting", size_tokens: 500, size_weth_in: 0.02, weth_out: 0.01 },
      0.00005,
    ),
    0.015,
  );
});

test("liveUnrealizedPnl subtracts gas for live positions", () => {
  assert.equal(
    liveUnrealizedPnl(
      { state: "open", size_tokens: 1000, size_weth_in: 0.02, weth_out: 0, gas_weth_total: 0.001 },
      0.00005,
    ),
    0.029,
  );
});

test("liveUnrealizedPnl returns null once a position is fully closed", () => {
  assert.equal(
    liveUnrealizedPnl({ state: "closed", size_tokens: 0, size_weth_in: 0.02, weth_out: 0.03 }, 0.00005),
    null,
  );
});

test("liveUnrealizedPnl returns null when the live price lookup failed", () => {
  assert.equal(
    liveUnrealizedPnl({ state: "open", size_tokens: 1000, size_weth_in: 0.02, weth_out: 0 }, null),
    null,
  );
});
