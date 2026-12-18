const $ = (id) => document.getElementById(id);
const TOKEN_KEY = "pump_admin_token";
const EXPLORER = "https://robinhoodchain.blockscout.com";
const GMGN = "https://gmgn.ai/robinhood";
const MOVE_MS = 15 * 60 * 1000;
const DEFAULT_HUBS = new Set(["spinner", "ecb429"]);
const MODE_LABEL = {
  scalp: "scalp - 70% @ +18%, 2m hold",
  hybrid: "hybrid - 70% @ +18%, 4m hold",
  trim: "trim - 40/20/15 @ +15/+25/+40, 10m",
  runner: "runner - 30/25 @ +19/+73, 30m",
  bank: "bank — quiet 26s, 70% @ +18%, 8m",
  ride: "ride — quiet 26s, 25/25/25 @ +18/+40/+80, 8m",
  pulse: "pulse — hybrid + 12s dead-open + 8m",
  custom: "custom",
};
const TAB_KEY = "pump_desk_tab";
const HOPPER_STALE_MS = 24 * 60 * 60 * 1000;
const HUB_META = {
  spinner: {
    title: "Desk spinner",
    job: "Spins Instant identities. Hopper leftover [3,8) ETH arms the next V3 leader. Never ours.",
  },
  ecb429: {
    title: "ecb429 spray",
    job: "Spray rail. Funds minions that trade after the V3 leader enters. Watch only — do not follow.",
  },
  a37e: { title: "a37e bag", job: "Other watched bag. Off by default." },
  "83b57": { title: "83b57 bag", job: "Other watched bag. Off by default." },
  e1ac: { title: "e1ac bag", job: "Other watched bag. Off by default." },
  "5af2": { title: "5af2 bag", job: "Other watched bag. Off by default." },
};
const SINK_META = {
  "0048236e": { title: "0048236e leftover", job: "Instant leftover contract. Internal [3, 12) ETH arms a fresh EOA. Not a treasury." },
  "519ff29f": { title: "519ff29f leftover", job: "Instant leftover contract. Internal [3, 12) ETH arms a fresh EOA. Not a treasury." },
  "17258d70": { title: "17258d70 leftover", job: "Instant leftover contract. Internal [3, 12) ETH arms a fresh EOA. Not a treasury." },
  "323ebaf1": { title: "323ebaf1 leftover", job: "Instant leftover contract. Internal [3, 12) ETH arms a fresh EOA. Not a treasury." },
};

let control = null;
let leaders = [];
let lastSinks = [];
let toastTimer = 0;
const lastPaint = {};

function shortAddr(value) {
  if (!value || value.length < 12) return value || "—";
  return `${value.slice(0, 6)}…${value.slice(-4)}`;
}

function fmtEth(value, digits = 4) {
  if (value == null || Number.isNaN(value)) return "—";
  const sign = value >= 0 ? "+" : "";
  return `${sign}${Number(value).toFixed(digits)}`;
}

function fmtPortEth(value) {
  if (value == null || Number.isNaN(value)) return "—";
  const digits = Number(value) >= 1 ? 3 : 4;
  return `${Number(value).toFixed(digits)} ETH`;
}

function fmtPortUsd(value) {
  if (value == null || Number.isNaN(value)) return "—";
  if (Number(value) >= 1000) {
    return `$${Math.round(Number(value)).toLocaleString("en-US")}`;
  }
  return `$${Number(value).toFixed(2)}`;
}

function fmtPct(value) {
  if (value == null || Number.isNaN(value)) return "—";
  return `${(value * 100).toFixed(1)}%`;
}

function fmtClock(value) {
  if (!value) return "—";
  const when = new Date(value);
  if (Number.isNaN(when.getTime())) return String(value).slice(11, 19);
  return when.toLocaleTimeString([], { hour12: false });
}

function ageLabel(value) {
  if (!value) return null;
  const delta = Date.now() - new Date(value).getTime();
  if (!Number.isFinite(delta) || delta < 0) return fmtClock(value);
  const minutes = Math.floor(delta / 60000);
  if (minutes < 1) return "now";
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h ago`;
  return `${Math.floor(hours / 24)}d ago`;
}

function isRecent(value) {
  if (!value) return false;
  const t = new Date(value).getTime();
  return Number.isFinite(t) && Date.now() - t < MOVE_MS;
}

function holdLabel(openedAt, closedAt) {
  if (!openedAt) return "—";
  const start = new Date(openedAt).getTime();
  const end = closedAt ? new Date(closedAt).getTime() : Date.now();
  if (!Number.isFinite(start) || !Number.isFinite(end) || end < start) return "—";
  const mins = Math.round((end - start) / 60000);
  if (mins < 1) return "<1m";
  if (mins < 60) return `${mins}m`;
  return `${Math.floor(mins / 60)}h ${mins % 60}m`;
}

function legsHtml(legs) {
  if (!legs || !legs.length) return "—";
  return legs.map((flag) => `<span class="${flag ? "on" : "off"}">${flag ? "●" : "○"}</span>`).join("");
}

function pnlClass(value) {
  if (value > 0) return "pnl-pos";
  if (value < 0) return "pnl-neg";
  return "";
}

function explorerAddr(addr) {
  return `${EXPLORER}/address/${addr}`;
}
function explorerTx(hash) {
  return `${EXPLORER}/tx/${hash}`;
}
function gmgnAddr(addr) {
  return `${GMGN}/address/${addr}`;
}
function gmgnToken(addr) {
  return `${GMGN}/token/${addr}`;
}
function addrCode(addr) {
  return `<code class="addr" title="${addr}">${shortAddr(addr)}</code>`;
}
function addrLinks(addr) {
  return `<span class="links"><a href="${explorerAddr(addr)}" target="_blank" rel="noreferrer">explorer</a><a href="${gmgnAddr(addr)}" target="_blank" rel="noreferrer">gmgn</a></span>`;
}
function copyBtn(value, label) {
  return `<button type="button" class="small copy-btn" data-copy="${value}" data-label="${label}">copy</button>`;
}
function bindCopies(root) {
  root.querySelectorAll(".copy-btn").forEach((el) => {
    el.addEventListener("click", () => copyText(el.dataset.copy, el.dataset.label || "Value"));
  });
}

function authHeaders(json) {
  const headers = {};
  if (json) headers["Content-Type"] = "application/json";
  const token = $("admin-token").value.trim();
  if (token) headers.Authorization = `Bearer ${token}`;
  return headers;
}

async function api(path, opts = {}) {
  const res = await fetch(path, {
    ...opts,
    headers: { ...authHeaders(!!opts.body), ...(opts.headers || {}) },
  });
  if (!res.ok) {
    let message = res.statusText;
    try {
      const body = await res.json();
      if (body.error) message = body.error;
    } catch (_) {}
    throw new Error(`${res.status}: ${message}`);
  }
  if (res.status === 204) return null;
  return res.json();
}

function setPulse(message, isErr) {
  const el = $("status");
  el.textContent = message;
  el.className = isErr ? "err" : "";
}

function toast(message, isErr) {
  const el = $("toast");
  el.hidden = false;
  el.textContent = message;
  el.className = isErr ? "toast err show" : "toast show";
  clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => {
    el.classList.remove("show");
    el.hidden = true;
  }, 4000);
}

function fallbackCopy(value) {
  const field = document.createElement("textarea");
  field.value = value;
  field.setAttribute("readonly", "");
  field.style.position = "fixed";
  field.style.left = "-9999px";
  document.body.appendChild(field);
  field.select();
  const ok = document.execCommand("copy");
  field.remove();
  return ok;
}

async function copyText(value, label) {
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(value);
    } else if (!fallbackCopy(value)) {
      throw new Error("clipboard denied");
    }
    toast(`${label} copied`);
  } catch (error) {
    if (fallbackCopy(value)) {
      toast(`${label} copied`);
      return;
    }
    toast(`Copy failed: ${error.message}`, true);
  }
}

function setInputIfIdle(id, value) {
  const el = $(id);
  if (document.activeElement === el) return;
  const next = value == null ? "" : String(value);
  if (el.value !== next) el.value = next;
}

function shouldPaint(key, data) {
  const raw = JSON.stringify(data);
  if (lastPaint[key] === raw) return false;
  lastPaint[key] = raw;
  return true;
}

function groupKey(addr) {
  return (addr || "").toLowerCase();
}

function newestTime(rows, field) {
  let best = 0;
  for (const row of rows) {
    const t = new Date(row[field] || 0).getTime();
    if (Number.isFinite(t) && t > best) best = t;
  }
  return best;
}

function groupCallbackPrinters(printers) {
  const groups = new Map();
  for (const row of printers) {
    const key = groupKey(row.drip_from) || "ungrouped";
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(row);
  }
  return groups;
}

function hopperIsStale(hopper, siblings, now, staleMs) {
  const created = new Date(hopper.created_at || 0).getTime();
  if (!Number.isFinite(created)) return true;
  if (now - created > staleMs) return true;
  let newest = 0;
  for (const row of siblings) {
    const t = new Date(row.created_at || 0).getTime();
    if (Number.isFinite(t) && t > newest) newest = t;
  }
  return created < newest;
}

function groupHoppersByVia(hoppers, now, staleMs) {
  const byVia = new Map();
  for (const hopper of hoppers) {
    const key = groupKey(hopper.via) || "ungrouped";
    if (!byVia.has(key)) byVia.set(key, []);
    byVia.get(key).push(hopper);
  }
  const groups = [];
  for (const [via, rows] of byVia) {
    const live = [];
    const stale = [];
    for (const hopper of rows) {
      if (hopperIsStale(hopper, rows, now, staleMs)) stale.push(hopper);
      else live.push(hopper);
    }
    groups.push({ via, live, stale, newest: newestTime(rows, "created_at") });
  }
  groups.sort((a, b) => b.newest - a.newest);
  return groups;
}

function rememberedOpen(root) {
  const open = new Set();
  if (!root) return open;
  root.querySelectorAll("details.desk-group[open]").forEach((el) => {
    if (el.dataset.key) open.add(el.dataset.key);
  });
  return open;
}

function shouldOpenGroup(key, newestKey, remembered) {
  if (remembered.size) return remembered.has(key);
  return key === newestKey;
}

function setPasteMsg(message, isErr) {
  const el = $("paste-msg");
  el.textContent = message;
  el.className = isErr ? "err" : "";
}

function parseAddress(raw) {
  const value = (raw || "").trim();
  if (!/^0x[0-9a-fA-F]{40}$/.test(value)) return null;
  return value;
}

function renderStatusWord(health, ctrl) {
  const el = $("status-word");
  const bar = $("top-bar");
  let word = "DISARMED";
  let cls = "disarmed";
  bar.classList.remove("killed-bar");
  if (ctrl && ctrl.killed) {
    word = "KILLED";
    cls = "killed";
    bar.classList.add("killed-bar");
  } else if (health && !health.feed_healthy) {
    word = "FEED DOWN";
    cls = "feed-down";
  } else if (ctrl && ctrl.armed) {
    word = "ARMED";
    cls = "armed";
  }
  el.textContent = word;
  el.className = `status-word ${cls}`;
}

function paintDeskMoving(hubs, hoppers, firing) {
  const moving =
    (hubs || []).some((hub) => isRecent(hub.last_out_at)) ||
    (hoppers || []).some((row) => isRecent(row.created_at)) ||
    (firing || []).some((row) => (row.source === "drip" || row.source === "treasury") && isRecent(row.armed_at));
  $("desk-moving").hidden = !moving;
}

function lastOutHtml(hub) {
  if (!hub.last_out_at) return `<div class="last-out quiet">quiet</div>`;
  const dest = hub.last_out_to ? shortAddr(hub.last_out_to) : "—";
  const eth = hub.last_out_eth != null ? `${Number(hub.last_out_eth).toFixed(2)} ETH` : "";
  return `<div class="last-out">last out ${ageLabel(hub.last_out_at)} · ${eth} → ${dest}</div>`;
}

function hubChip(hub) {
  const meta = HUB_META[hub.label] || { title: hub.label, job: "Watched bag. Never ours." };
  const moving = isRecent(hub.last_out_at);
  const spray = hub.label === "ecb429";
  const pill = !hub.enabled ? "off" : spray ? "spray" : "watching";
  const pillCls = !hub.enabled ? "bad" : spray ? "warn" : "ok";
  const chip = document.createElement("article");
  chip.className = `hub-chip ${hub.enabled ? "on" : "off"}${spray ? " spray" : ""}${moving ? " moving" : ""}`;
  chip.innerHTML = `
    <div class="card-top">
      <span class="card-title">${meta.title}</span>
      <span class="pill ${pillCls}">${pill}</span>
    </div>
    <p class="card-job">${meta.job}</p>
    ${addrCode(hub.address)}
    ${lastOutHtml(hub)}
    <div class="card-actions">
      ${copyBtn(hub.address, meta.title)}
      ${addrLinks(hub.address)}
      <label class="toggle"><input type="checkbox" class="treasury-enabled" data-addr="${hub.address}" ${hub.enabled ? "checked" : ""}> watch</label>
    </div>
  `;
  return chip;
}

function sinkChip(sink) {
  const meta = SINK_META[sink.label] || { title: sink.label, job: "Instant leftover contract. Not a treasury." };
  const chip = document.createElement("article");
  chip.className = `hub-chip ${sink.enabled ? "on" : "off"}`;
  chip.innerHTML = `
    <div class="card-top">
      <span class="card-title">${meta.title}</span>
      <span class="pill ${sink.enabled ? "ok" : "bad"}">${sink.enabled ? "watching" : "off"}</span>
    </div>
    <p class="card-job">${meta.job}</p>
    ${addrCode(sink.address)}
    <div class="card-actions">
      ${copyBtn(sink.address, meta.title)}
      ${addrLinks(sink.address)}
      <label class="toggle"><input type="checkbox" class="sink-enabled" data-addr="${sink.address}" ${sink.enabled ? "checked" : ""}> watch</label>
    </div>
  `;
  return chip;
}

function renderEmptySinkChips(sinks) {
  const row = $("sink-row");
  row.innerHTML = "";
  for (const sink of sinks) {
    row.appendChild(sinkChip(sink));
  }
  bindCopies(row);
  row.querySelectorAll(".sink-enabled").forEach((el) => {
    el.addEventListener("change", () => toggleSink(el.dataset.addr, el.checked));
  });
  row.hidden = !sinks.length;
}

function renderTreasuries(treasuries) {
  const main = $("hub-row");
  const other = $("other-hub-row");
  main.innerHTML = "";
  other.innerHTML = "";
  for (const treasury of treasuries) {
    const chip = hubChip(treasury);
    if (DEFAULT_HUBS.has(treasury.label)) main.appendChild(chip);
    else other.appendChild(chip);
  }
  bindCopies(main);
  bindCopies(other);
  document.querySelectorAll(".treasury-enabled").forEach((el) => {
    el.addEventListener("change", () => toggleTreasury(el.dataset.addr, el.checked));
  });
}

function capitalCard(wallet, otherWallets, extra) {
  const pnlHtml = `
    <div class="card-pnl">
      <span>Realized <b class="${pnlClass(wallet.realized_pnl_eth)}">${fmtEth(wallet.realized_pnl_eth)}</b></span>
      <span>Unrealized <b class="${pnlClass(wallet.unrealized_pnl_eth)}">${fmtEth(wallet.unrealized_pnl_eth)}</b></span>
    </div>`;
  const nonceHtml =
    wallet.nonce != null
      ? `<div class="card-meta">nonce <span class="mono">${wallet.nonce}</span></div>`
      : "";
  const sweepHtml =
    otherWallets.length > 0
      ? `<div class="sweep-row" data-from="${wallet.address}">
          <select class="sweep-dest" aria-label="Sweep destination">
            ${otherWallets
              .map(
                (dest) =>
                  `<option value="${dest.address}">${dest.label || shortAddr(dest.address)}</option>`,
              )
              .join("")}
          </select>
          <input type="number" class="sweep-amount" step="0.001" min="0" placeholder="ETH" aria-label="Sweep amount">
          <button type="button" class="small sweep-btn">Sweep</button>
        </div>`
      : "";
  const seedHtml = `<span class="wallet-seeded ${wallet.seeded ? "yes" : "no"}">${
    wallet.seeded ? "seeded" : "unseeded"
  }</span>`;
  return `
    <article class="cap-card ${wallet.status}">
      <div class="card-top">
        <span class="card-title">${wallet.label || "Hot wallet (V3)"}</span>
        <span class="wallet-status ${wallet.status}">${wallet.status}</span>
        ${seedHtml}
      </div>
      <p class="card-job">Signs. Holds the V3 bag. No swapper on this bot.</p>
      ${addrCode(wallet.address)}
      <div class="card-meta">${Number(wallet.eth || 0).toFixed(4)} ETH</div>
      ${pnlHtml}
      ${nonceHtml}
      <div class="card-actions">
        ${copyBtn(wallet.address, wallet.label || "Hot wallet")}
        ${addrLinks(wallet.address)}
        ${extra || ""}
      </div>
      ${sweepHtml}
    </article>
  `;
}

async function loadControl() {
  control = await api("/control");
  if (document.activeElement !== $("armed")) $("armed").checked = control.armed;
  if (document.activeElement !== $("copy-leftover")) $("copy-leftover").checked = control.copy_leftover;
  if (document.activeElement !== $("copy-callback")) $("copy-callback").checked = control.copy_callback;
  if (document.activeElement !== $("auto-arm")) $("auto-arm").checked = control.auto_arm;
  $("unkill").disabled = !control.killed;
  setInputIfIdle("gas-gwei", control.defaults.gas_gwei);
  setInputIfIdle("buy-weth", control.defaults.buy_weth);
}

async function loadHealth() {
  const health = await api("/health");
  renderStatusWord(health, control);
}

async function loadToday() {
  const today = await api("/analytics/today");
  $("realized").textContent = fmtEth(today.realized_pnl_eth);
  $("unrealized").textContent = fmtEth(today.unrealized_pnl_eth);
  $("win-rate").textContent = fmtPct(today.win_rate);
  $("buys").textContent = today.buys;
  $("buy-fails").textContent = today.buy_fails;
}

function paintLeaderRowsInto(tbody, rows, allowPulse, emptyText) {
  tbody.innerHTML = "";
  if (!rows.length) {
    tbody.innerHTML = `<tr><td class="empty" colspan="7">${emptyText || "None."}</td></tr>`;
    return;
  }
  const modes = allowPulse
    ? ["scalp", "hybrid", "trim", "runner", "bank", "ride", "pulse"]
    : ["scalp", "hybrid", "trim", "runner", "bank", "ride"];
  for (const leader of rows) {
    const mode = leader.mode || "hybrid";
    const source = leader.source === "manual" ? "you" : leader.source === "callback" ? "cb" : leader.source || "seed";
    const last = leader.last_event || (leader.drip_eth != null ? `${leader.drip_eth.toFixed(2)} ETH` : "—");
    const tr = document.createElement("tr");
    tr.innerHTML = `
      <td class="addr">${addrCode(leader.address)} ${copyBtn(leader.address, "Leader")} ${addrLinks(leader.address)}</td>
      <td><span class="badge ${source}">${source}</span></td>
      <td><input type="checkbox" data-addr="${leader.address}" class="leader-enabled" ${leader.enabled ? "checked" : ""}></td>
      <td class="num"><input type="number" class="leader-size" data-addr="${leader.address}" step="0.001" min="0.000001" value="${Number(leader.buy_weth)}"></td>
      <td>
        <select class="leader-mode" data-addr="${leader.address}">
          ${modes.map((name) =>
            `<option value="${name}" ${mode === name ? "selected" : ""}>${MODE_LABEL[name] || name}</option>`
          ).join("")}
        </select>
      </td>
      <td class="muted">${last}</td>
      <td><button type="button" class="small del-leader" data-addr="${leader.address}">Del</button></td>
    `;
    tbody.appendChild(tr);
  }
  bindCopies(tbody);
  tbody.querySelectorAll(".leader-enabled").forEach((el) => {
    el.addEventListener("change", () => toggleLeader(el.dataset.addr, el.checked));
  });
  tbody.querySelectorAll(".leader-mode").forEach((el) => {
    el.addEventListener("change", () => setLeaderMode(el.dataset.addr, el.value));
  });
  tbody.querySelectorAll(".leader-size").forEach((el) => {
    el.addEventListener("change", () => setLeaderSize(el.dataset.addr, Number(el.value)));
  });
  tbody.querySelectorAll(".del-leader").forEach((el) => {
    el.addEventListener("click", () => deleteLeader(el.dataset.addr));
  });
}

function paintLeaderRows(tableId, rows, allowPulse) {
  paintLeaderRowsInto(
    $(tableId).querySelector("tbody"),
    rows,
    allowPulse,
    "No leftover-follow leaders.",
  );
}

function leaderTableHtml() {
  return `<table>
    <thead>
      <tr>
        <th>Address</th>
        <th>Source</th>
        <th>On</th>
        <th>Size ETH</th>
        <th>Mode</th>
        <th>Last</th>
        <th></th>
      </tr>
    </thead>
    <tbody></tbody>
  </table>`;
}

function hopperTableHtml() {
  return `<table>
    <thead>
      <tr>
        <th>Address</th>
        <th>Via</th>
        <th>ETH</th>
        <th>Since</th>
        <th></th>
      </tr>
    </thead>
    <tbody></tbody>
  </table>`;
}

function fillHopperRows(tbody, rows) {
  tbody.innerHTML = "";
  if (!rows.length) {
    tbody.innerHTML = `<tr><td class="empty" colspan="5">None.</td></tr>`;
    return;
  }
  for (const hopper of rows) {
    const tr = document.createElement("tr");
    tr.innerHTML = `
      <td class="addr">${addrCode(hopper.address)} ${copyBtn(hopper.address, "Hopper")} ${addrLinks(hopper.address)}</td>
      <td><span class="badge drip">${shortAddr(hopper.via)}</span></td>
      <td class="num">${Number(hopper.drip_eth).toFixed(2)}</td>
      <td class="muted">${ageLabel(hopper.created_at) || fmtClock(hopper.created_at)}</td>
      <td><button type="button" class="small danger del-hopper" data-addr="${hopper.address}">Remove</button></td>
    `;
    tbody.appendChild(tr);
  }
}

function callbackGroupEl(group, open) {
  const on = group.rows.filter((row) => row.enabled);
  const off = group.rows.filter((row) => !row.enabled);
  const meta = SINK_META[group.sink.label] || { title: group.sink.label || "Ungrouped" };
  const lastArm = newestTime(group.rows, "armed_at");
  const el = document.createElement("details");
  el.className = "desk-group";
  el.dataset.key = group.key;
  el.open = open;
  const watch = group.sink.address
    ? `<label class="toggle"><input type="checkbox" class="sink-enabled" data-addr="${group.sink.address}" ${group.sink.enabled ? "checked" : ""}> watch</label>`
    : "";
  el.innerHTML = `
    <summary class="group-head">
      <span class="group-title">${meta.title}</span>
      ${watch}
      <span class="group-counts">${on.length} on / ${off.length} off</span>
      <span class="group-last">${lastArm ? `last arm ${fmtClock(lastArm)}` : "no arm yet"}</span>
    </summary>
    <div class="group-on">${leaderTableHtml()}</div>
    ${off.length ? `<details class="drawer group-off"><summary>${off.length} off / drained</summary><div class="group-off-body">${leaderTableHtml()}</div></details>` : ""}
  `;
  paintLeaderRowsInto(el.querySelector(".group-on tbody"), on, false, "None on.");
  if (off.length) {
    paintLeaderRowsInto(el.querySelector(".group-off-body tbody"), off, false, "None.");
  }
  el.querySelectorAll(".group-head .toggle").forEach((label) => {
    label.addEventListener("click", (event) => event.stopPropagation());
  });
  return el;
}

function paintCallbackDesk(sinks, printers) {
  const root = $("callback-groups");
  const remembered = rememberedOpen(root);
  const bySink = groupCallbackPrinters(printers);
  const known = [];
  const other = [];
  const used = new Set();
  for (const sink of sinks) {
    const key = groupKey(sink.address);
    const rows = bySink.get(key) || [];
    used.add(key);
    const entry = { key, sink, rows, newest: newestTime(rows, "armed_at") };
    if (SINK_META[sink.label]) known.push(entry);
    else other.push(entry);
  }
  for (const [key, rows] of bySink) {
    if (used.has(key)) continue;
    other.push({
      key,
      sink: {
        address: key === "ungrouped" ? "" : key,
        label: key === "ungrouped" ? "Ungrouped" : shortAddr(key),
        enabled: false,
      },
      rows,
      newest: newestTime(rows, "armed_at"),
    });
  }
  const knownWith = known.filter((group) => group.rows.length);
  const knownEmpty = known.filter((group) => !group.rows.length);
  const otherWith = other.filter((group) => group.rows.length);
  const otherEmpty = other.filter((group) => !group.rows.length && group.key !== "ungrouped");
  renderEmptySinkChips(knownEmpty.map((group) => group.sink));
  const newestKey = [...knownWith, ...otherWith].sort((a, b) => b.newest - a.newest)[0]?.key;
  root.innerHTML = "";
  if (!printers.length) {
    const empty = document.createElement("p");
    empty.className = "empty";
    empty.textContent = "No Instant callback printers. Next leftover [3, 12) internal arms here.";
    root.appendChild(empty);
  }
  for (const group of knownWith.sort((a, b) => b.newest - a.newest)) {
    root.appendChild(callbackGroupEl(group, shouldOpenGroup(group.key, newestKey, remembered)));
  }
  if (otherWith.length || otherEmpty.length) {
    const drawer = document.createElement("details");
    drawer.className = "drawer";
    drawer.innerHTML = `<summary>Other sinks</summary><div class="other-sink-body"></div>`;
    const body = drawer.querySelector(".other-sink-body");
    for (const group of otherWith.sort((a, b) => b.newest - a.newest)) {
      body.appendChild(callbackGroupEl(group, shouldOpenGroup(group.key, newestKey, remembered)));
    }
    if (otherEmpty.length) {
      const chips = document.createElement("div");
      chips.className = "card-row";
      for (const group of otherEmpty) chips.appendChild(sinkChip(group.sink));
      body.appendChild(chips);
    }
    root.appendChild(drawer);
  }
  root.querySelectorAll(".sink-enabled").forEach((el) => {
    el.addEventListener("change", () => toggleSink(el.dataset.addr, el.checked));
  });
}

function hopperGroupEl(group, open) {
  const el = document.createElement("details");
  el.className = "desk-group";
  el.dataset.key = group.via;
  el.open = open;
  const viaLabel = group.via === "ungrouped" ? "Ungrouped" : shortAddr(group.via);
  el.innerHTML = `
    <summary class="group-head">
      <span class="group-title">${viaLabel}</span>
      <span class="group-counts">${group.live.length} hopper${group.live.length === 1 ? "" : "s"}</span>
    </summary>
    <div class="group-on">${hopperTableHtml()}</div>
    ${group.stale.length ? `<details class="drawer group-off"><summary>Stale (${group.stale.length})</summary><div class="group-off-body">${hopperTableHtml()}</div></details>` : ""}
  `;
  fillHopperRows(el.querySelector(".group-on tbody"), group.live);
  if (group.stale.length) {
    fillHopperRows(el.querySelector(".group-off-body tbody"), group.stale);
  }
  return el;
}

function paintHopperGroups(rows) {
  const root = $("hopper-groups");
  const remembered = rememberedOpen(root);
  const groups = groupHoppersByVia(rows, Date.now(), HOPPER_STALE_MS);
  const liveParents = groups.filter((group) => group.live.length);
  const staleOnly = groups.filter((group) => !group.live.length && group.stale.length);
  const newestKey = liveParents[0]?.via;
  root.innerHTML = "";
  if (!rows.length) {
    const empty = document.createElement("p");
    empty.className = "empty";
    empty.textContent = "No leftover watchers.";
    root.appendChild(empty);
    return;
  }
  for (const group of liveParents) {
    root.appendChild(hopperGroupEl(group, shouldOpenGroup(group.via, newestKey, remembered)));
  }
  if (staleOnly.length) {
    const drawer = document.createElement("details");
    drawer.className = "drawer";
    drawer.innerHTML = `<summary>Stale</summary><div class="stale-body"></div>`;
    const body = drawer.querySelector(".stale-body");
    for (const group of staleOnly) {
      body.appendChild(hopperGroupEl(group, false));
    }
    root.appendChild(drawer);
  }
  bindCopies(root);
  root.querySelectorAll(".del-hopper").forEach((el) => {
    el.addEventListener("click", () => deleteHopper(el.dataset.addr));
  });
}

async function loadLeaders() {
  leaders = await api("/leaders");
  if (document.activeElement && document.activeElement.classList.contains("leader-size")) {
    return leaders;
  }
  if (!shouldPaint("leaders", leaders)) return leaders;
  paintLeaderRows(
    "leaders-table",
    leaders.filter((row) => row.source !== "callback"),
    true,
  );
  paintCallbackDesk(
    lastSinks,
    leaders.filter((row) => row.source === "callback"),
  );
  return leaders;
}

async function loadHoppers() {
  const rows = await api("/hoppers");
  if (!shouldPaint("hoppers", rows)) return rows;
  paintHopperGroups(rows);
  return rows;
}

function txCell(hash) {
  if (!hash) return "—";
  return `${copyBtn(hash, "Tx")} <a href="${explorerTx(hash)}" target="_blank" rel="noreferrer">${shortAddr(hash)}</a>`;
}

async function loadPositions() {
  const body = await api("/positions");
  const fails = await api("/events?kind=buy_fail").catch(() => []);
  if (!shouldPaint("positions", { body, fails })) return;
  const tbody = $("positions-table").querySelector("tbody");
  tbody.innerHTML = "";
  const open = body.open || [];
  if (!open.length) {
    tbody.innerHTML = `<tr><td class="empty" colspan="7">No open bags.</td></tr>`;
  }
  for (const position of open) {
    const tr = document.createElement("tr");
    tr.innerHTML = `
      <td class="addr">${addrCode(position.token)} ${copyBtn(position.token, "Token")} <a href="${gmgnToken(position.token)}" target="_blank" rel="noreferrer">gmgn</a></td>
      <td class="addr">${position.wallet_address ? addrCode(position.wallet_address) : "—"}</td>
      <td class="addr">${addrCode(position.sender)} ${copyBtn(position.sender, "Leader")}</td>
      <td class="num">${position.last_mark_price?.toFixed?.(6) ?? "—"}</td>
      <td class="legs">${legsHtml(position.legs_fired)}</td>
      <td class="num ${pnlClass(position.realized_pnl_eth)}">${fmtEth(position.realized_pnl_eth)}</td>
      <td><button type="button" class="small danger flat" data-id="${position.id}">Flat</button></td>
    `;
    tbody.appendChild(tr);
  }
  bindCopies(tbody);
  tbody.querySelectorAll(".flat").forEach((el) => {
    el.addEventListener("click", () => flatten(el.dataset.id));
  });

  const tape = $("tape-table").querySelector("tbody");
  tape.innerHTML = "";
  const closed = (body.recent || []).filter((row) => row.status === "closed");
  const failRows = (fails || []).map((event) => ({
    kind: "fail",
    at: event.at,
    token: (event.message.match(/0x[a-fA-F0-9]{40}/) || [""])[0],
    why: event.message,
    tx: (event.message.match(/tx=(0x[a-fA-F0-9]+)/) || [])[1] || null,
    pnl: null,
    hold: "—",
    leader: null,
    wallet: null,
  }));
  const tradeRows = closed.map((position) => ({
    kind: position.realized_pnl_eth > 0 ? "win" : position.realized_pnl_eth < 0 ? "loss" : "flat",
    at: position.last_fill_at || position.opened_at,
    token: position.token,
    why: position.exit_reason || position.status,
    tx: position.exit_tx || position.entry_tx,
    pnl: position.realized_pnl_eth,
    hold: holdLabel(position.opened_at, position.last_fill_at),
    leader: position.sender,
    wallet: position.wallet_address,
  }));
  const rows = [...failRows, ...tradeRows].sort((a, b) => new Date(b.at) - new Date(a.at));
  if (!rows.length) {
    tape.innerHTML = `<tr><td class="empty" colspan="8">No closed trades or failed buys yet.</td></tr>`;
  }
  for (const row of rows) {
    const tr = document.createElement("tr");
    if (row.kind === "fail") tr.className = "tape-fail";
    tr.innerHTML = `
      <td><span class="badge ${row.kind}">${row.kind}</span></td>
      <td class="addr">${row.token ? `${addrCode(row.token)} ${copyBtn(row.token, "Token")} <a href="${gmgnToken(row.token)}" target="_blank" rel="noreferrer">gmgn</a>` : "—"}</td>
      <td class="addr">${row.wallet ? `<a href="${gmgnAddr(row.wallet)}" target="_blank" rel="noreferrer">${addrCode(row.wallet)}</a>` : "—"}</td>
      <td class="addr">${row.leader ? `${addrCode(row.leader)} ${copyBtn(row.leader, "Leader")}` : "—"}</td>
      <td class="num ${pnlClass(row.pnl)}">${row.pnl == null ? "—" : fmtEth(row.pnl)}</td>
      <td class="muted">${row.hold}</td>
      <td class="muted" title="${row.why || ""}">${row.why || "—"}</td>
      <td class="mono">${txCell(row.tx)}</td>`;
    tape.appendChild(tr);
  }
  bindCopies(tape);
}

async function loadEvents() {
  const rows = await api("/events");
  if (!shouldPaint("events", rows)) return;
  const ul = $("event-log");
  ul.innerHTML = "";
  for (const event of rows.filter((row) => row.kind !== "buy_fail").slice(0, 40)) {
    const li = document.createElement("li");
    li.className = `evt-${event.kind}`;
    li.textContent = `${event.kind} ${fmtClock(event.at)} ${event.message}`;
    ul.appendChild(li);
  }
}

async function loadTreasuries() {
  const rows = await api("/treasuries");
  if (!shouldPaint("treasuries", rows)) return rows;
  renderTreasuries(rows);
  return rows;
}

async function loadSinks() {
  const rows = await api("/callback-sinks");
  lastSinks = rows;
  if (!shouldPaint("sinks", rows)) return rows;
  paintCallbackDesk(
    rows,
    leaders.filter((row) => row.source === "callback"),
  );
  return rows;
}

async function loadWallets() {
  const wallets = await api("/wallets");
  if (!shouldPaint("wallets", wallets)) return;
  const row = $("wallet-row");
  row.innerHTML = "";
  for (const wallet of wallets) {
    const others = wallets.filter(
      (other) => other.address.toLowerCase() !== wallet.address.toLowerCase(),
    );
    const wrap = document.createElement("div");
    wrap.innerHTML = capitalCard(
      wallet,
      others,
      `<label class="toggle"><input type="checkbox" class="wallet-enabled" data-addr="${wallet.address}" ${wallet.enabled ? "checked" : ""}> signing wallet</label>`,
    );
    row.appendChild(wrap.firstElementChild);
  }
  bindCopies(row);
  row.querySelectorAll(".wallet-enabled").forEach((el) => {
    el.addEventListener("change", () => toggleWallet(el.dataset.addr, el.checked));
  });
  row.querySelectorAll(".sweep-btn").forEach((el) => {
    el.addEventListener("click", () => {
      const sweepRow = el.closest(".sweep-row");
      const from = sweepRow.dataset.from;
      const to = sweepRow.querySelector(".sweep-dest").value;
      const amount = Number(sweepRow.querySelector(".sweep-amount").value);
      sweepWallet(from, to, amount);
    });
  });
}

async function loadPortfolio() {
  const port = await api("/portfolio");
  const usd = Object.prototype.hasOwnProperty.call(port, "port_usd")
    ? fmtPortUsd(port.port_usd)
    : "—";
  $("portfolio-nav").textContent = `${fmtPortEth(port.port_eth)} · ${usd}`;
}

async function sweepWallet(from, to, amountEth) {
  if (!amountEth || amountEth <= 0 || !Number.isFinite(amountEth)) {
    toast("Enter a positive ETH amount", true);
    return;
  }
  if (!confirm(`Sweep ${amountEth} ETH to ${shortAddr(to)}?`)) return;
  try {
    const result = await api("/wallet/sweep", {
      method: "POST",
      body: JSON.stringify({ from, to, amount_eth: amountEth }),
    });
    toast(`Sweep ok · ${shortAddr(result.tx_hash)}`);
    delete lastPaint.wallets;
    await loadWallets();
  } catch (error) {
    toast(error.message, true);
  }
}

async function patchControl(patch) {
  await api("/control", {
    method: "PUT",
    body: JSON.stringify({
      armed: patch.armed ?? control.armed,
      killed: patch.killed ?? control.killed,
      auto_arm: patch.auto_arm ?? control.auto_arm,
      copy_leftover: patch.copy_leftover ?? control.copy_leftover,
      copy_callback: patch.copy_callback ?? control.copy_callback,
      defaults: {
        buy_weth: patch.buy_weth ?? control.defaults.buy_weth,
        gas_gwei: patch.gas_gwei ?? control.defaults.gas_gwei,
        exit: control.defaults.exit,
      },
    }),
  });
  await loadControl();
  await loadHealth();
  await loadLeaders();
}

async function toggleSink(addr, enabled) {
  delete lastPaint.sinks;
  await api(`/callback-sinks/${addr}`, {
    method: "PUT",
    body: JSON.stringify({ enabled }),
  });
  await loadSinks();
  toast(enabled ? "Callback sink watching" : "Callback sink off");
}

function showDeskTab(tab) {
  const leftover = tab !== "callback";
  $("tab-leftover").hidden = !leftover;
  $("tab-callback").hidden = leftover;
  $("tab-btn-leftover").classList.toggle("on", leftover);
  $("tab-btn-callback").classList.toggle("on", !leftover);
  sessionStorage.setItem(TAB_KEY, leftover ? "leftover" : "callback");
}

async function toggleTreasury(addr, enabled) {
  delete lastPaint.treasuries;
  await api(`/treasuries/${addr}`, {
    method: "PUT",
    body: JSON.stringify({ enabled }),
  });
  await loadTreasuries();
  toast(enabled ? "Hub watching" : "Hub off");
}

async function toggleWallet(addr, enabled) {
  delete lastPaint.wallets;
  await api(`/wallets/${addr}`, {
    method: "PUT",
    body: JSON.stringify({ enabled }),
  });
  await loadWallets();
  toast(enabled ? "Signing wallet on" : "Signing wallet off");
}

async function watchLeader(armBot) {
  const address = parseAddress($("paste-leader").value);
  if (!address) {
    setPasteMsg("Need a 0x address (40 hex chars).", true);
    return;
  }
  const size = Number($("buy-weth").value) || 0.005;
  try {
    const saved = await api("/leaders", {
      method: "POST",
      body: JSON.stringify({
        address,
        enabled: true,
        buy_weth: size,
        gas_gwei: null,
        mode: "hybrid",
        exit: control.defaults.exit,
        arm_bot: armBot,
      }),
    });
    const short = shortAddr(saved.address);
    if (armBot) {
      setPasteMsg(`Watching ${short}. Bot ARMED. Next >=3 ETH buy copies at ${size} ETH, hybrid.`);
    } else {
      setPasteMsg(`Watching ${short}. Bot stays ${control.armed ? "ARMED" : "DISARMED"}.`);
    }
    $("paste-leader").value = "";
    await refresh();
  } catch (error) {
    setPasteMsg(error.message, true);
  }
}

async function toggleLeader(addr, enabled) {
  const leader = leaders.find((row) => row.address.toLowerCase() === addr.toLowerCase());
  if (!leader) return;
  delete lastPaint.leaders;
  await api("/leaders", {
    method: "POST",
    body: JSON.stringify({ ...leader, enabled, arm_bot: false }),
  });
  await loadLeaders();
}

async function setLeaderMode(addr, mode) {
  const leader = leaders.find((row) => row.address.toLowerCase() === addr.toLowerCase());
  if (!leader) return;
  delete lastPaint.leaders;
  await api("/leaders", {
    method: "POST",
    body: JSON.stringify({ ...leader, mode, arm_bot: false }),
  });
  await loadLeaders();
}

async function setLeaderSize(addr, buy_weth) {
  const leader = leaders.find((row) => row.address.toLowerCase() === addr.toLowerCase());
  if (!leader) return;
  if (!Number.isFinite(buy_weth) || buy_weth <= 0) {
    toast("Size must be > 0", true);
    delete lastPaint.leaders;
    await loadLeaders();
    return;
  }
  delete lastPaint.leaders;
  await api("/leaders", {
    method: "POST",
    body: JSON.stringify({ ...leader, buy_weth, arm_bot: false }),
  });
  await loadLeaders();
}

async function deleteLeader(addr) {
  delete lastPaint.leaders;
  await api(`/leaders/${addr}`, { method: "DELETE" });
  await loadLeaders();
}

async function deleteHopper(addr) {
  delete lastPaint.hoppers;
  await api(`/hoppers/${addr}`, { method: "DELETE" });
  await loadHoppers();
}

async function flatten(id) {
  try {
    delete lastPaint.positions;
    await api(`/positions/${id}/flat`, { method: "POST" });
    await loadPositions();
    toast("Flat requested");
  } catch (e) {
    toast(e.message, true);
    delete lastPaint.positions;
    await loadPositions();
  }
}

async function refresh() {
  try {
    await loadControl();
    const [, , firing, hoppers, , hubs] = await Promise.all([
      loadHealth(),
      loadToday(),
      loadLeaders(),
      loadHoppers(),
      loadPositions(),
      loadTreasuries(),
      loadSinks(),
      loadWallets(),
      loadPortfolio(),
      loadEvents(),
    ]);
    paintDeskMoving(hubs, hoppers, firing || leaders);
    setPulse(`Updated ${new Date().toLocaleTimeString()}`);
  } catch (error) {
    setPulse(error.message, true);
  }
}

$("admin-token").value = localStorage.getItem(TOKEN_KEY) || "";
$("admin-token").addEventListener("change", () => {
  localStorage.setItem(TOKEN_KEY, $("admin-token").value.trim());
});
$("armed").addEventListener("change", () => patchControl({ armed: $("armed").checked }).then(() => toast($("armed").checked ? "Armed" : "Disarmed")));
$("copy-leftover").addEventListener("change", () => patchControl({ copy_leftover: $("copy-leftover").checked }).then(() => toast($("copy-leftover").checked ? "Leftover-follow on" : "Leftover-follow off")));
$("copy-callback").addEventListener("change", () => patchControl({ copy_callback: $("copy-callback").checked }).then(() => toast($("copy-callback").checked ? "Instant callback on" : "Instant callback off")));
$("auto-arm").addEventListener("change", () => patchControl({ auto_arm: $("auto-arm").checked }));
$("kill").addEventListener("click", () => {
  if (!confirm("Kill — stop new buys and flatten every open bag. Autoexit keeps running.")) return;
  patchControl({ killed: true, armed: false }).then(() => toast("Killed — flattening open bags", true));
});
$("unkill").addEventListener("click", () => {
  if (!confirm("Clear the kill state? Sends remain blocked until you arm.")) return;
  patchControl({ killed: false }).then(() => toast("Kill cleared; still disarmed"));
});
$("buy-weth").addEventListener("change", () => patchControl({ buy_weth: Number($("buy-weth").value) }));
$("gas-gwei").addEventListener("change", () => patchControl({ gas_gwei: Number($("gas-gwei").value) }));
$("watch-arm").addEventListener("click", () => watchLeader(true));
$("watch-only").addEventListener("click", () => watchLeader(false));
$("paste-leader").addEventListener("keydown", (event) => {
  if (event.key === "Enter") watchLeader(true);
});
$("tab-btn-leftover").addEventListener("click", () => showDeskTab("leftover"));
$("tab-btn-callback").addEventListener("click", () => showDeskTab("callback"));
showDeskTab(sessionStorage.getItem(TAB_KEY) === "callback" ? "callback" : "leftover");

refresh();
setInterval(refresh, 4000);
