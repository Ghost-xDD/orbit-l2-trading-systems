/**
 * Browser-side callers for the dashboard's own `/api/admin/*` route
 * handlers (see `app/api/admin/*`, which hold `RADAR_ADMIN_TOKEN` and proxy
 * into `core`). The browser never sees that token — it only carries the
 * Basic Auth session `middleware.ts` already required to load the page.
 */

async function parseBody(res: Response): Promise<unknown> {
  const text = await res.text();
  if (!text) return null;
  try {
    return JSON.parse(text);
  } catch {
    return text;
  }
}

function errorMessage(body: unknown, status: number): string {
  if (body && typeof body === "object" && "error" in body && typeof (body as { error: unknown }).error === "string") {
    return (body as { error: string }).error;
  }
  if (typeof body === "string" && body) return body;
  return `request failed (${status})`;
}

export async function postAdmin<T = unknown>(action: string, body?: unknown): Promise<T> {
  const res = await fetch(`/api/admin/${action}`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: body != null ? JSON.stringify(body) : undefined,
  });
  const parsed = await parseBody(res);
  if (!res.ok) throw new Error(errorMessage(parsed, res.status));
  return parsed as T;
}

export async function getAdmin<T = unknown>(action: string): Promise<T> {
  const res = await fetch(`/api/admin/${action}`, { cache: "no-store" });
  const parsed = await parseBody(res);
  if (!res.ok) throw new Error(errorMessage(parsed, res.status));
  return parsed as T;
}

export async function deleteAdmin<T = unknown>(action: string): Promise<T> {
  const res = await fetch(`/api/admin/${action}`, { method: "DELETE" });
  const parsed = await parseBody(res);
  if (!res.ok) throw new Error(errorMessage(parsed, res.status));
  return parsed as T;
}
