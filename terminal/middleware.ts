import { NextRequest, NextResponse } from "next/server";

/**
 * HTTP Basic Auth over the entire dashboard (pages + `/api/admin/*`). The
 * dashboard is publicly reachable (docs/DEPLOYMENT.md) and — as of the Live
 * Ops panel — can now toggle the kill switch, change exec mode, approve/
 * reject live entries, and force-close positions, so it needs its own
 * "is this actually an operator" check independent of the core's
 * `RADAR_ADMIN_TOKEN` (see `lib/core.ts`): that token guards
 * server-to-server calls into `core`, this guards the browser-to-dashboard
 * hop in front of it.
 *
 * Unset `DASHBOARD_BASIC_AUTH_USER`/`PASS` (default) disables the gate
 * entirely — same empty-means-disabled convention as `RADAR_ADMIN_TOKEN` and
 * `HOT_WALLET_KEY`, so local dev needs zero setup. Set both before exposing
 * this dashboard beyond a trusted network — see docs/DEPLOYMENT.md.
 */
export function middleware(request: NextRequest): NextResponse {
  const user = process.env.DASHBOARD_BASIC_AUTH_USER;
  const pass = process.env.DASHBOARD_BASIC_AUTH_PASS;
  if (!user || !pass) {
    return NextResponse.next();
  }

  const header = request.headers.get("authorization");
  if (header?.startsWith("Basic ")) {
    // `atob` (not Buffer) so this runs unmodified under the edge runtime
    // Next.js defaults middleware to.
    const decoded = atob(header.slice("Basic ".length));
    const sep = decoded.indexOf(":");
    const providedUser = sep === -1 ? decoded : decoded.slice(0, sep);
    const providedPass = sep === -1 ? "" : decoded.slice(sep + 1);
    if (providedUser === user && providedPass === pass) {
      return NextResponse.next();
    }
  }

  return new NextResponse("Authentication required", {
    status: 401,
    headers: { "WWW-Authenticate": 'Basic realm="Radar Live Ops"' },
  });
}

export const config = {
  // Everything except Next's own static asset pipeline — includes every
  // page AND every /api/admin/* route, so the proxy routes are never
  // reachable without first clearing Basic Auth.
  matcher: "/((?!_next/static|_next/image|favicon.ico).*)",
};
