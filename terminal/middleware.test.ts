import assert from "node:assert/strict";
import test from "node:test";
import { NextRequest } from "next/server";
import { middleware } from "./middleware";

function req(headers: Record<string, string> = {}): NextRequest {
  return new NextRequest("http://localhost:3000/executor", { headers });
}

function withAuthEnv(user: string | undefined, pass: string | undefined, fn: () => void) {
  const prevUser = process.env.DASHBOARD_BASIC_AUTH_USER;
  const prevPass = process.env.DASHBOARD_BASIC_AUTH_PASS;
  if (user === undefined) delete process.env.DASHBOARD_BASIC_AUTH_USER;
  else process.env.DASHBOARD_BASIC_AUTH_USER = user;
  if (pass === undefined) delete process.env.DASHBOARD_BASIC_AUTH_PASS;
  else process.env.DASHBOARD_BASIC_AUTH_PASS = pass;
  try {
    fn();
  } finally {
    if (prevUser === undefined) delete process.env.DASHBOARD_BASIC_AUTH_USER;
    else process.env.DASHBOARD_BASIC_AUTH_USER = prevUser;
    if (prevPass === undefined) delete process.env.DASHBOARD_BASIC_AUTH_PASS;
    else process.env.DASHBOARD_BASIC_AUTH_PASS = prevPass;
  }
}

function basicAuthHeader(user: string, pass: string): string {
  return `Basic ${Buffer.from(`${user}:${pass}`).toString("base64")}`;
}

test("middleware passes every request through when the Basic Auth env vars are unset (local dev default)", () => {
  withAuthEnv(undefined, undefined, () => {
    const res = middleware(req());
    assert.equal(res.status, 200); // NextResponse.next() reports 200 with no body
  });
});

test("middleware rejects a request with no Authorization header once creds are configured", () => {
  withAuthEnv("ops", "letmein", () => {
    const res = middleware(req());
    assert.equal(res.status, 401);
    assert.equal(res.headers.get("www-authenticate")?.startsWith("Basic"), true);
  });
});

test("middleware rejects the wrong username/password", () => {
  withAuthEnv("ops", "letmein", () => {
    const res = middleware(req({ authorization: basicAuthHeader("ops", "wrong") }));
    assert.equal(res.status, 401);
  });
});

test("middleware accepts the exact configured username/password", () => {
  withAuthEnv("ops", "letmein", () => {
    const res = middleware(req({ authorization: basicAuthHeader("ops", "letmein") }));
    assert.equal(res.status, 200);
  });
});

test("middleware rejects a non-Basic Authorization header", () => {
  withAuthEnv("ops", "letmein", () => {
    const res = middleware(req({ authorization: "Bearer sometoken" }));
    assert.equal(res.status, 401);
  });
});
