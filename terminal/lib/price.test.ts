import assert from "node:assert/strict";
import test from "node:test";
import { formatUsd, wethToUsd } from "./price";

test("wethToUsd multiplies by the ETH/USD price", () => {
  assert.equal(wethToUsd(0.001, 1780), 1.78);
});

test("wethToUsd returns null when the price is unknown", () => {
  assert.equal(wethToUsd(0.001, null), null);
});

test("wethToUsd handles zero cleanly", () => {
  assert.equal(wethToUsd(0, 1780), 0);
});

test("formatUsd renders null as an empty string (price unavailable)", () => {
  assert.equal(formatUsd(null), "");
});

test("formatUsd shows 4 decimals under $1 so small trades aren't rounded to $0.00", () => {
  assert.equal(formatUsd(0.0178), "$0.0178");
});

test("formatUsd shows 2 decimals between $1 and $1000", () => {
  assert.equal(formatUsd(95.4), "$95.40");
});

test("formatUsd adds thousands separators at $1000+", () => {
  assert.equal(formatUsd(12345.678), "$12,345.68");
});

test("formatUsd renders exactly zero as $0.00", () => {
  assert.equal(formatUsd(0), "$0.00");
});

test("formatUsd prefixes negative amounts with a minus sign", () => {
  assert.equal(formatUsd(-2.5), "-$2.50");
});
