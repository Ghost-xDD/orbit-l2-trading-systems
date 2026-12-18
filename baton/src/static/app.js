const $ = (id) => document.getElementById(id);
const TOKEN_KEY = "baton_admin_token";

let state = null;
let packsState = null;
let filling = false;

function token() {
  return $("admin-token").value.trim();
}

function headers(json) {
  const h = {};
  if (json) h["content-type"] = "application/json";
  const t = token();
  if (t) h.authorization = `Bearer ${t}`;
  return h;
}

function setStatus(msg, err) {
  const el = $("status");
  el.textContent = msg;
  el.classList.toggle("error", !!err);
}

function escapeHtml(value) {
  return String(value ?? "").replace(/[&<>"']/g, (ch) =>
    ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[ch],
  );
}

function shortPk(value) {
  if (!value) return "—";
  if (value.length < 12) return value;
  return `${value.slice(0, 4)}…${value.slice(-4)}`;
}

function gmgnHref(mint) {
  return `https://gmgn.ai/sol/token/${mint}`;
}

function mintLink(mint) {
  if (!mint) return "—";
  const href = escapeHtml(gmgnHref(mint));
  return `<a href="${href}" target="_blank" rel="noopener">${escapeHtml(shortPk(mint))}</a>`;
}

function solFromLamports(lamports) {
  if (lamports == null) return "—";
  return `${(Number(lamports) / 1e9).toFixed(2)} SOL`;
}

function statusClass(word) {
  if (word === "KILL") return "killed";
  if (word === "ARMED") return "armed";
  if (word === "DRY") return "dry";
  return "disarmed";
}

function metroFocused() {
  const form = $("metro-form");
  return form && form.contains(document.activeElement);
}

function fillMetro(exit) {
  if (!exit || metroFocused()) return;
  const seat = (exit.tp_legs && exit.tp_legs[0]) || {};
  $("seatbelt-pct").value = seat.sell_pct ?? "";
  $("seatbelt-trigger").value = seat.trigger_pct ?? "";
  $("metro-secs").value = exit.metro_secs ?? "";
  $("metro-sell").value = exit.metro_sell_pct ?? "";
  $("metro-peels").value = exit.metro_max_peels ?? "";
  $("trail-pct").value = exit.trail_pct ?? "";
  $("hard-stop").value = exit.hard_stop_pct ?? "";
  $("max-hold-min").value = exit.max_hold_secs ? exit.max_hold_secs / 60 : "";
}

function readMetro() {
  const sell = Number($("seatbelt-pct").value);
  const trigger = Number($("seatbelt-trigger").value);
  const holdMin = $("max-hold-min").value;
  return {
    tp_legs: [{ sell_pct: sell, trigger_pct: trigger }],
    trailing_enabled: Number($("trail-pct").value) > 0,
    trail_pct: Number($("trail-pct").value),
    max_hold_secs: holdMin === "" ? null : Math.round(Number(holdMin) * 60),
    hard_stop_pct: $("hard-stop").value === "" ? null : Number($("hard-stop").value),
    tp1_timeout_secs:
      state && state.exit && state.exit.tp1_timeout_secs != null
        ? Number(state.exit.tp1_timeout_secs)
        : 45,
    metro_secs: Number($("metro-secs").value),
    metro_sell_pct: Number($("metro-sell").value),
    metro_max_peels: Number($("metro-peels").value),
  };
}

async function postControl(path, body) {
  const res = await fetch(path, {
    method: "POST",
    headers: headers(body !== undefined),
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!res.ok) {
    let msg = `${res.status}`;
    try {
      const j = await res.json();
      if (j.error) msg = j.error;
    } catch (_) {}
    throw new Error(msg);
  }
}

function ysEl(id) {
  let el = $(id);
  if (el) return el;
  el = document.createElement("span");
  el.id = id;
  const parent = $("ys-health");
  if (parent) parent.appendChild(el);
  return el;
}

function renderYs(s) {
  const status = s.feed_status || "—";
  const feedStatus = ysEl("feed-status");
  feedStatus.textContent = status;
  feedStatus.className = status === "LIVE" ? "feed-live" : "feed-degraded";
  const age = s.last_stream_activity_age_secs ?? s.last_ys_slot_age_secs ?? s.last_ys_age_secs;
  const live = s.live_head_slot ?? s.last_ys_slot;
  const endp = s.endpoint_head_slot;
  ysEl("ys-slot-age").textContent =
    live == null ? "YS —" : `head ${live}${endp != null ? ` / ${endp}` : ""}`;
  ysEl("ys-lag").textContent = s.lag_slots == null ? "lag —" : `lag ${s.lag_slots}`;
  const tgt = s.last_target_signature;
  ysEl("ys-target").textContent = tgt
    ? `tgt ${tgt.slice(0, 8)}… #${s.last_target_slot ?? "?"}`
    : "tgt —";
  ysEl("ys-recovery").textContent = s.recovery_active
    ? `rec ${s.recovery_from_slot ?? "?"}→${s.recovery_to_slot ?? "?"} @${s.recovery_current_slot ?? "?"}`
    : "rec off";
  ysEl("ys-queues").textContent =
    `q P${s.priority_depth ?? 0}/${s.priority_drops ?? 0} N${s.normal_depth ?? 0}/${s.normal_drops ?? 0} r${s.reconnects ?? 0}`;
  const gapObj = s.last_gap;
  const gap =
    s.last_ys_gap ||
    (gapObj && (gapObj.reason || [gapObj.from_slot, gapObj.to_slot].filter((v) => v != null).join("..")));
  ysEl("ys-gap").textContent = gap ? `gap ${gap}` : "gap —";
}

function renderHot(s) {
  $("ptr-launcher").textContent = s.current_launcher || "—";
  const drain = s.last_drain;
  $("ptr-drain").textContent = drain?.pubkey || "—";
  $("drain-amount").textContent = drain ? solFromLamports(drain.hop_amount_lamports) : "—";
  $("ptr-pin").textContent = s.pin || "—";

  const pending = s.pending || [];
  if (!pending.length) {
    $("pending-list").textContent = "—";
    return;
  }
  $("pending-list").innerHTML = pending
    .map((p) => {
      const ttl = p.ttl_remaining_secs == null ? "—" : `${p.ttl_remaining_secs}s`;
      return `<span class="pending-chip"><code>${escapeHtml(shortPk(p.pubkey))}</code> ${solFromLamports(p.hop_amount_lamports)} · ttl ${escapeHtml(String(ttl))}</span>`;
    })
    .join("");
}

function renderArmed(rows) {
  const tbody = $("armed-table").querySelector("tbody");
  if (!rows || !rows.length) {
    tbody.innerHTML = `<tr><td class="empty" colspan="4">no armed mints</td></tr>`;
    return;
  }
  tbody.innerHTML = rows
    .map((row) => {
      const href = escapeHtml(row.gmgn || gmgnHref(row.mint));
      return `<tr>
        <td><a href="${href}" target="_blank" rel="noopener">${escapeHtml(shortPk(row.mint))}</a></td>
        <td class="mono">${escapeHtml(shortPk(row.launcher))}</td>
        <td class="mono">${escapeHtml(shortPk(row.curve))}</td>
        <td class="mono">${escapeHtml(row.ts_unix ?? "—")}</td>
      </tr>`;
    })
    .join("");
}

function openRows(s) {
  if (Array.isArray(s.open_positions) && s.open_positions.length) return s.open_positions;
  return s.open_position ? [s.open_position] : [];
}

function renderOpen(s) {
  const tbody = $("open-table").querySelector("tbody");
  const rows = openRows(s);
  if (!rows.length) {
    tbody.innerHTML = `<tr><td class="empty" colspan="8">no open bags</td></tr>`;
    return;
  }
  tbody.innerHTML = rows
    .map((pos) => {
      const m = pos.marks || {};
      return `<tr>
        <td class="mono">${escapeHtml(pos.lane || "—")}</td>
        <td>${mintLink(pos.mint)}</td>
        <td class="mono">${escapeHtml(shortPk(pos.pool))}</td>
        <td class="num">${m.entry_price ?? "—"}</td>
        <td class="num">${m.mark_price ?? "—"}</td>
        <td class="num">${m.remaining_tokens ?? "—"}</td>
        <td class="num">${m.metro_peels ?? 0}</td>
        <td><button type="button" class="button button-small button-warn" data-flat-mint="${escapeHtml(pos.mint)}">Close</button></td>
      </tr>`;
    })
    .join("");
}

function renderLanes(s) {
  const lanes = s.lane_buy_sol || {};
  const enabled = s.lane_enabled || {};
  if (document.activeElement !== $("lane-leftover-size")) {
    $("lane-leftover-size").value = lanes.leftover ?? s.buy_sol ?? 0.05;
  }
  if (document.activeElement !== $("lane-pack-a-size")) {
    $("lane-pack-a-size").value = lanes.pack_a ?? 0.05;
  }
  if (document.activeElement !== $("lane-pack-b-size")) {
    $("lane-pack-b-size").value = lanes.pack_b ?? 0.05;
  }
  $("lane-leftover-enable").checked = enabled.leftover ?? !!s.armed;
  $("lane-pack-a-enable").checked = !!enabled.pack_a;
  $("lane-pack-b-enable").checked = !!enabled.pack_b;
}

function renderTape(rows) {
  const tbody = $("tape-table").querySelector("tbody");
  const list = (rows || []).slice().reverse();
  if (!list.length) {
    tbody.innerHTML = `<tr><td class="empty" colspan="3">empty tape</td></tr>`;
    return;
  }
  tbody.innerHTML = list
    .slice(0, 80)
    .map(
      (row) => `<tr>
        <td class="mono">${escapeHtml(row.kind)}</td>
        <td class="mono">${escapeHtml(row.reason)}</td>
        <td>${row.mint ? mintLink(row.mint) : "—"}</td>
      </tr>`,
    )
    .join("");
}

function renderPacks(body) {
  packsState = body;
  const el = $("packs-list");
  const packs = (body && body.packs) || [];
  if (!packs.length) {
    el.innerHTML = `<p class="empty">no packs</p>`;
    return;
  }
  el.innerHTML = packs
    .map((pack) => {
      const pairs = (pack.opener_pairs || [])
        .map((p) => `<li><code>${escapeHtml(shortPk(p.a))}</code> + <code>${escapeHtml(shortPk(p.b))}</code></li>`)
        .join("");
      const wallets = (pack.grind_wallets || [])
        .map((w) => `<li><code>${escapeHtml(shortPk(w))}</code></li>`)
        .join("");
      return `<article class="pack-row">
        <label class="toggle">${escapeHtml(pack.label || pack.id)}
          <input type="checkbox" data-pack-enable="${escapeHtml(pack.id)}" ${pack.enabled ? "checked" : ""}>
        </label>
        <div class="hint">pairs</div>
        <ul>${pairs || "<li>—</li>"}</ul>
        <div class="hint">wallets</div>
        <ul>${wallets || "<li>—</li>"}</ul>
      </article>`;
    })
    .join("");
}

function applyState(s) {
  state = s;
  const word = s.status_word || "DISARMED";
  const badge = $("status-word");
  badge.textContent = word;
  badge.className = `status-word ${statusClass(word)}`;
  $("wallet-sol").textContent = s.wallet_sol ?? "—";
  $("wallet-pk").textContent = s.wallet_pubkey || "—";
  renderYs(s);
  if (!filling) {
    filling = true;
    $("dry-run").checked = !!s.dry_run;
    if (document.activeElement !== $("buy-sol")) $("buy-sol").value = s.buy_sol ?? 0.05;
    if (document.activeElement !== $("jito-tip")) $("jito-tip").value = s.jito_tip_sol ?? 0.001;
    fillMetro(s.exit);
    renderLanes(s);
    filling = false;
  }
  $("arm-button").textContent = s.armed ? "Disarm" : "Arm";
  $("kill-toggle").textContent = s.killed ? "Clear kill" : "Kill";
  renderHot(s);
  renderArmed(s.armed_mints);
  renderOpen(s);
  renderTape(s.tape);
}

async function refresh() {
  try {
    const res = await fetch("/state");
    if (!res.ok) throw new Error(`state ${res.status}`);
    applyState(await res.json());
  } catch (err) {
    setStatus(`poll failed: ${err.message}`, true);
  }
}

async function refreshPacks() {
  try {
    const res = await fetch("/packs");
    if (!res.ok) throw new Error(`packs ${res.status}`);
    renderPacks(await res.json());
  } catch (err) {
    setStatus(`packs: ${err.message}`, true);
  }
}

async function onArm() {
  try {
    await postControl("/control/arm", { armed: !(state && state.armed) });
    await refresh();
  } catch (err) {
    setStatus(`arm: ${err.message}`, true);
  }
}

async function onDry() {
  if (filling) return;
  try {
    await postControl("/control/dry", { dry_run: $("dry-run").checked });
    await refresh();
  } catch (err) {
    setStatus(`dry: ${err.message}`, true);
  }
}

async function onHeaderSize() {
  if (filling) return;
  try {
    await postControl("/control/size", {
      buy_sol: Number($("buy-sol").value),
    });
    await refresh();
  } catch (err) {
    setStatus(`size: ${err.message}`, true);
  }
}

async function onLaneSize() {
  if (filling) return;
  try {
    await postControl("/control/size", {
      leftover: Number($("lane-leftover-size").value),
      pack_a: Number($("lane-pack-a-size").value),
      pack_b: Number($("lane-pack-b-size").value),
    });
    await refresh();
  } catch (err) {
    setStatus(`size: ${err.message}`, true);
  }
}

async function onTip() {
  if (filling) return;
  try {
    await postControl("/control/tip", { jito_tip_sol: Number($("jito-tip").value) });
    await refresh();
  } catch (err) {
    setStatus(`tip: ${err.message}`, true);
  }
}

async function onKill() {
  try {
    await postControl("/control/kill", { killed: !(state && state.killed) });
    await refresh();
  } catch (err) {
    setStatus(`kill: ${err.message}`, true);
  }
}

async function onFlat() {
  try {
    await postControl("/control/flat", {});
    setStatus("flatten requested");
    await refresh();
  } catch (err) {
    setStatus(`flat: ${err.message}`, true);
  }
}

async function onFlatMint(mint) {
  try {
    await postControl("/control/flat", { mint });
    setStatus(`close ${shortPk(mint)}`);
    await refresh();
  } catch (err) {
    setStatus(`flat: ${err.message}`, true);
  }
}

async function onLaneClose(lane) {
  const pos = openRows(state || {}).find((p) => p.lane === lane);
  if (!pos || !pos.mint) {
    setStatus(`no open bag on ${lane}`);
    return;
  }
  await onFlatMint(pos.mint);
}

async function onPin() {
  const raw = $("pin-input").value.trim();
  try {
    await postControl("/control/pin", { pubkey: raw === "" ? null : raw });
    $("pin-input").value = "";
    await refresh();
  } catch (err) {
    setStatus(`pin: ${err.message}`, true);
  }
}

async function onFollow() {
  const raw = $("follow-input").value.trim();
  if (!raw) {
    setStatus("follow needs a pubkey", true);
    return;
  }
  try {
    await postControl("/control/follow", { pubkey: raw });
    $("follow-input").value = "";
    setStatus(`following ${shortPk(raw)}`);
    await refresh();
  } catch (err) {
    setStatus(`follow: ${err.message}`, true);
  }
}

async function onExit() {
  try {
    await postControl("/control/exit", readMetro());
    setStatus("metronome saved");
    await refresh();
  } catch (err) {
    setStatus(`exit: ${err.message}`, true);
  }
}

async function savePacks(next) {
  await postControl("/packs", next);
  await refreshPacks();
  await refresh();
}

async function onPackEnable(id, enabled) {
  if (!packsState) await refreshPacks();
  const next = {
    packs: (packsState.packs || []).map((p) =>
      p.id === id ? { ...p, enabled } : p,
    ),
  };
  try {
    await savePacks(next);
  } catch (err) {
    setStatus(`packs: ${err.message}`, true);
    await refreshPacks();
  }
}

async function onAddPair() {
  const id = $("packs-id").value;
  const a = $("packs-pair-a").value.trim();
  const b = $("packs-pair-b").value.trim();
  if (!a || !b) {
    setStatus("pair needs two pubkeys", true);
    return;
  }
  if (!packsState) await refreshPacks();
  const next = {
    packs: (packsState.packs || []).map((p) =>
      p.id === id
        ? { ...p, opener_pairs: [...(p.opener_pairs || []), { a, b }] }
        : p,
    ),
  };
  try {
    await savePacks(next);
    $("packs-pair-a").value = "";
    $("packs-pair-b").value = "";
    setStatus("pair added");
  } catch (err) {
    setStatus(`packs: ${err.message}`, true);
  }
}

async function onAddWallet() {
  const id = $("packs-id").value;
  const wallet = $("packs-wallet").value.trim();
  if (!wallet) {
    setStatus("wallet pubkey required", true);
    return;
  }
  if (!packsState) await refreshPacks();
  const next = {
    packs: (packsState.packs || []).map((p) =>
      p.id === id
        ? { ...p, grind_wallets: [...(p.grind_wallets || []), wallet] }
        : p,
    ),
  };
  try {
    await savePacks(next);
    $("packs-wallet").value = "";
    setStatus("wallet added");
  } catch (err) {
    setStatus(`packs: ${err.message}`, true);
  }
}

function bind() {
  const saved = localStorage.getItem(TOKEN_KEY);
  if (saved) $("admin-token").value = saved;
  $("admin-token").addEventListener("change", () => {
    localStorage.setItem(TOKEN_KEY, token());
  });
  $("arm-button").addEventListener("click", onArm);
  $("dry-run").addEventListener("change", onDry);
  $("buy-sol").addEventListener("change", onHeaderSize);
  $("jito-tip").addEventListener("change", onTip);
  $("kill-toggle").addEventListener("click", onKill);
  $("flatten").addEventListener("click", onFlat);
  $("pin-save").addEventListener("click", onPin);
  $("follow-save").addEventListener("click", onFollow);
  $("exit-save").addEventListener("click", onExit);
  $("lane-leftover-size").addEventListener("change", onLaneSize);
  $("lane-pack-a-size").addEventListener("change", onLaneSize);
  $("lane-pack-b-size").addEventListener("change", onLaneSize);
  $("lane-leftover-enable").addEventListener("change", onArm);
  $("lane-leftover-close").addEventListener("click", () => onLaneClose("leftover_early"));
  $("lane-pack-a-close").addEventListener("click", () => onLaneClose("pack_a"));
  $("lane-pack-b-close").addEventListener("click", () => onLaneClose("pack_b"));
  $("packs-add-pair").addEventListener("click", onAddPair);
  $("packs-add-wallet").addEventListener("click", onAddWallet);
  $("open-table").addEventListener("click", (ev) => {
    const btn = ev.target.closest("[data-flat-mint]");
    if (btn) onFlatMint(btn.getAttribute("data-flat-mint"));
  });
  $("packs-list").addEventListener("change", (ev) => {
    const box = ev.target.closest("[data-pack-enable]");
    if (box) onPackEnable(box.getAttribute("data-pack-enable"), box.checked);
  });
  $("lane-pack-a-enable").addEventListener("change", () => {
    onPackEnable("pack_a", $("lane-pack-a-enable").checked);
  });
  $("lane-pack-b-enable").addEventListener("change", () => {
    onPackEnable("pack_b", $("lane-pack-b-enable").checked);
  });
  refresh();
  refreshPacks();
  setInterval(refresh, 2000);
}

bind();
