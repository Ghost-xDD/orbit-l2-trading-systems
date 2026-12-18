# Leaderboard fetch runbook (manual/agent-driven, browser required)

Repeat this for each period: `1d`, `7d`, `30d`. Do `7d` or `30d` first (either solves the
Cloudflare challenge for the session); subsequent periods in the same browser tab/session
go straight through without re-challenging.

1. **Navigate** to:
   ```
   https://gmgn.ai/defi/quotation/v1/rank/robinhood/wallets/{PERIOD}
     ?tag=smart_degen&tag=pump_smart&orderby=pnl_{PERIOD}&direction=desc
     &device_id=<from an active gmgn.ai dashboard session's network tab>
     &fp_did=<same>&client_id=<same>&from_app=gmgn&app_ver=<same>
     &tz_name=Africa%2FLagos&tz_offset=3600&app_lang=en-US&os=web&worker=0
   ```
   **Important**: `orderby` must match `{PERIOD}` (`orderby=pnl_1d` for the `1d` path,
   etc). Mismatched orderby silently returns a differently-sorted list that looks plausible
   but isn't what you think — this bit us on the first run (copying a URL with
   `orderby=pnl_30d` into the `/7d` path path gave a byte-identical list to `/30d`).

2. If you see "Just a moment... Performing security verification", wait ~2s and re-check —
   Cloudflare's JS challenge resolves automatically in a real browser, no interaction
   needed. Confirm via a quick eval before pulling the full body:
   ```js
   JSON.parse(document.body.innerText).data.rank.length   // should be a number, not throw
   ```

3. **Dump the body** in ~52,000-character chunks via CDP `Runtime.evaluate`
   (`document.body.innerText.slice(START, END)`) — full response is ~200KB and exceeds the
   inline-return size, so each chunk gets written to a `~/.cursor/browser-logs/cdp-response-*.json`
   file automatically. Four chunks of ~52-54k covers it; check `document.body.innerText.length`
   first to size the last chunk.

4. **Reassemble**: each log file's JSON has the chunk string nested under
   `result.result.value` (or similar) — see `analyze_roster.py`'s `_reassemble()` for the
   exact unwrap logic. Concatenate chunks in order, `json.loads()` the result, save as
   `lb_{PERIOD}.json`.

5. Repeat for the other 2 periods, then run `python3 analyze_roster.py lb_1d.json
   lb_7d.json lb_30d.json`.

## Known fragility

- This is an undocumented internal endpoint. GMGN can change the path, params, or
  fingerprint requirements at any time with no notice.
- `device_id`/`fp_did`/`client_id` were captured from one real dashboard session (2026-07-15).
  Unclear how long these stay valid or whether they're tied to the specific browser
  fingerprint that generated them — if a fetch starts failing, grab fresh values from
  the Network tab on https://gmgn.ai's wallet ranking page.
- Treat this as an occasional manual snapshot tool, not something to poll on a schedule —
  see README's ethical note.
