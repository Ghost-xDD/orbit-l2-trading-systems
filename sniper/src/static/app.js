const $ = (id) => document.getElementById(id);

const TOKEN_KEY = "sniper_admin_token";
const EXPLORER = "https://robinhoodchain.blockscout.com";
const GMGN = "https://gmgn.ai/robinhood";
const MOVE_MS = 15 * 60 * 1000;
const VENUE = "Instant CREATE";
const MODE_LABEL = {
  scalp: "scalp",
  hybrid: "hybrid",
  trim: "trim",
  runner: "runner",
  custom: "custom",
};
const HUB_META = {
  spinner: {
    title: "Desk spinner",
    job: "Spins the next Instant identity. Watch outs. Never ours.",
  },
  treasury: {
    title: "Industrial treasury",
    job: "Fat Instant bankroll. Sniper arms ≥8 ETH drips.",
  },
  "working-cap": {
    title: "Working cap",
    job: "Same class as treasury. Never arm.",
  },
};

let control = null;
let senders = [];
let editingSender = null;
let toastTimer = 0;
const lastPaint = {};

function shortAddr(a) {
  if (!a || a.length < 12) return a || "—";
  return `${a.slice(0, 6)}…${a.slice(-4)}`;
}

function fmtEth(n, digits = 4) {
  if (n == null || Number.isNaN(n)) return "—";
  const s = n >= 0 ? "+" : "";
  return `${s}${Number(n).toFixed(digits)}`;
}

function fmtPct(n) {
  if (n == null || Number.isNaN(n)) return "—";
  return `${(n * 100).toFixed(1)}%`;
}

function fmtTime(value) {
  if (!value) return "—";
  const when = new Date(value);
  if (Number.isNaN(when.getTime())) return value;
  return when.toLocaleTimeString([], { hour12: false });
}

function ageLabel(value) {
  if (!value) return null;
  const delta = Date.now() - new Date(value).getTime();
  if (!Number.isFinite(delta) || delta < 0) return fmtTime(value);
  const mins = Math.floor(delta / 60000);
  if (mins < 1) return "now";
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.floor(mins / 60);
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
  return legs.map((f) => `<span class="${f ? "on" : "off"}">${f ? "●" : "○"}</span>`).join("");
}

function pnlClass(v) {
  if (v > 0) return "pnl-pos";
  if (v < 0) return "pnl-neg";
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
  const h = {};
  if (json) h["Content-Type"] = "application/json";
  const t = $("admin-token").value.trim();
  if (t) h.Authorization = `Bearer ${t}`;
  return h;
}

async function api(path, opts = {}) {
  const res = await fetch(path, {
    ...opts,
    headers: { ...authHeaders(!!opts.body), ...(opts.headers || {}) },
  });
  if (!res.ok) {
    let msg = res.statusText;
    try {
      const j = await res.json();
      if (j.error) msg = j.error;
    } catch (_) {}
    throw new Error(`${res.status}: ${msg}`);
  }
  if (res.status === 204) return null;
  return res.json();
}

function setPulse(msg, isErr) {
  const el = $("status");
  el.textContent = msg;
  el.className = isErr ? "err" : "";
}

function toast(msg, isErr) {
  const el = $("toast");
  el.hidden = false;
  el.textContent = msg;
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
  } catch (e) {
    if (fallbackCopy(value)) {
      toast(`${label} copied`);
      return;
    }
    toast(`Copy failed: ${e.message}`, true);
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

function setPasteMsg(msg, isErr) {
  const el = $("paste-msg");
  el.textContent = msg;
  el.className = isErr ? "err" : "";
}

function defaultExit() {
  return {
    tp_legs: [
      { sell_pct: 50, trigger_pct: 20 },
      { sell_pct: 30, trigger_pct: 50 },
    ],
    trailing_enabled: true,
    trail_pct: 25,
    max_hold_secs: 900,
    hard_stop_pct: null,
    tp1_timeout_secs: null,
  };
}

function parseAddress(raw) {
  const value = (raw || "").trim();
  if (!/^0x[0-9a-fA-F]{40}$/.test(value)) return null;
  return value;
}

function renderStatusWord(health) {
  const el = $("status-word");
  const bar = $("top-bar");
  let word = "DISARMED";
  let cls = "disarmed";
  bar.classList.remove("killed-bar");
  if (health && health.killed) {
    word = "KILLED";
    cls = "killed";
    bar.classList.add("killed-bar");
  } else if (health && !health.feed_healthy) {
    word = "FEED DOWN";
    cls = "feed-down";
  } else if (health && health.armed) {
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
    (firing || []).some((row) => row.source === "drip" && isRecent(row.armed_at));
  const el = $("desk-moving");
  el.hidden = !moving;
}

function senderBadge(source) {
  if (source === "drip") return "drip";
  if (source === "hub") return "hub";
  return "you";
}

function senderForWrite(address) {
  const existing = senders.find((row) => row.address.toLowerCase() === address.toLowerCase());
  if (existing) return { ...existing };
  return {
    address,
    enabled: true,
    buy_weth: Number($("buy-weth").value) || control?.defaults?.buy_weth || 0.05,
    gas_gwei: null,
    mode: "hybrid",
    exit: control?.defaults?.exit || defaultExit(),
  };
}

function lastOutHtml(hub) {
  if (!hub.last_out_at) return `<div class="last-out quiet">quiet</div>`;
  const dest = hub.last_out_to ? shortAddr(hub.last_out_to) : "—";
  const eth = hub.last_out_eth != null ? `${Number(hub.last_out_eth).toFixed(2)} ETH` : "";
  return `<div class="last-out">last out ${ageLabel(hub.last_out_at)} · ${eth} → ${dest}</div>`;
}

async function loadControl() {
  control = await api("/control");
  if (document.activeElement !== $("armed")) $("armed").checked = control.armed;
  $("unkill").disabled = !control.killed;
  if (document.activeElement !== $("auto-arm")) {
    $("auto-arm").checked = control.auto_arm_from_drips !== false;
  }
  setInputIfIdle("gas-gwei", control.defaults.gas_gwei);
  setInputIfIdle("buy-weth", control.defaults.buy_weth);
}

async function loadHealth() {
  const health = await api("/health");
  const pill = $("feed-pill");
  pill.textContent = health.feed_healthy ? "feed ok" : "feed down";
  pill.className = `pill ${health.feed_healthy ? "ok" : "bad"}`;
  if (health.killed) pill.textContent += " · killed";
  renderStatusWord(health);
}

async function loadToday() {
  const d = await api("/analytics/today");
  $("realized").textContent = fmtEth(d.realized_pnl_eth);
  $("unrealized").textContent = fmtEth(d.unrealized_pnl_eth);
  $("win-rate").textContent = fmtPct(d.win_rate);
  $("buys").textContent = d.buys;
  $("buy-fails").textContent = d.buy_fails;
  $("detect-misses").textContent = d.detect_misses;
}

async function loadHubs() {
  const hubs = await api("/hubs");
  if (!shouldPaint("hubs", hubs)) {
    paintDeskMoving(hubs, JSON.parse(lastPaint.hoppers || "null"), senders);
    return hubs;
  }
  const strip = $("desk-strip");
  strip.innerHTML = "";
  for (const hub of hubs) {
    const meta = HUB_META[hub.label] || { title: hub.label, job: "Watched hub. Never ours." };
    const moving = isRecent(hub.last_out_at);
    const chip = document.createElement("article");
    chip.className = `hub-chip ${hub.enabled ? "on" : "off"}${moving ? " moving" : ""}`;
    chip.innerHTML = `
      <div class="card-top">
        <span class="card-title">${meta.title}</span>
        <span class="pill ${hub.enabled ? "ok" : "bad"}">${hub.enabled ? "watching" : "off"}</span>
      </div>
      <p class="card-job">${meta.job}</p>
      ${addrCode(hub.address)}
      ${lastOutHtml(hub)}
      <div class="card-actions">
        ${copyBtn(hub.address, meta.title)}
        ${addrLinks(hub.address)}
        <label class="toggle"><input type="checkbox" class="hub-enabled" data-addr="${hub.address}" ${hub.enabled ? "checked" : ""}> watch</label>
      </div>
    `;
    strip.appendChild(chip);
  }
  bindCopies(strip);
  strip.querySelectorAll(".hub-enabled").forEach((el) => {
    el.addEventListener("change", () => toggleHub(el.dataset.addr, el.checked));
  });
  return hubs;
}

function capitalCard(title, job, address, eth, status, extra) {
  return `
    <article class="cap-card ${status}">
      <div class="card-top">
        <span class="card-title">${title}</span>
        <span class="wallet-status ${status}">${status}</span>
      </div>
      <p class="card-job">${job}</p>
      ${addrCode(address)}
      <div class="card-meta">${Number(eth || 0).toFixed(4)} ETH</div>
      <div class="card-actions">
        ${copyBtn(address, title)}
        ${addrLinks(address)}
        ${extra || ""}
      </div>
    </article>
  `;
}

async function loadWallets() {
  const wallets = await api("/wallets");
  if (!shouldPaint("wallets", wallets)) return;
  const row = $("wallet-row");
  row.innerHTML = "";
  for (const wallet of wallets) {
    const wrap = document.createElement("div");
    wrap.style.display = "contents";
    const toggle = `<label class="toggle"><input type="checkbox" class="wallet-enabled" data-addr="${wallet.address}" ${wallet.enabled ? "checked" : ""}> signing wallet</label>`;
    wrap.innerHTML =
      capitalCard(
        wallet.label || "Hot wallet",
        "Signs. Pays gas. Owns the Instant swapper.",
        wallet.address,
        wallet.eth,
        wallet.status,
        toggle,
      ) +
      (wallet.swapper
        ? capitalCard(
            wallet.swapper_label || "Instant swapper",
            "Holds the Instant float. Not a hub. Not a treasury.",
            wallet.swapper,
            wallet.swapper_eth,
            wallet.status === "off" ? "off" : "ready",
            "",
          )
        : "");
    row.appendChild(wrap);
  }
  bindCopies(row);
  row.querySelectorAll(".wallet-enabled").forEach((el) => {
    el.addEventListener("change", () => toggleWallet(el.dataset.addr, el.checked));
  });
}

async function loadSenders() {
  senders = await api("/senders");
  if (!shouldPaint("senders", senders)) return senders;
  const tbody = $("senders-table").querySelector("tbody");
  tbody.innerHTML = "";
  for (const s of senders) {
    const mode = s.mode || "custom";
    const badge = senderBadge(s.source);
    const last = s.last_event || (s.drip_eth != null ? `${s.drip_eth} ETH via ${shortAddr(s.drip_from)}` : "—");
    const modeOpts = ["scalp", "trim", "hybrid", "runner"]
      .map((name) => `<option value="${name}" ${mode === name ? "selected" : ""}>${MODE_LABEL[name]}</option>`)
      .join("");
    const customOpt = mode === "custom" ? `<option value="custom" selected disabled>${MODE_LABEL.custom}</option>` : "";
    const tr = document.createElement("tr");
    tr.innerHTML = `
      <td class="addr">${addrCode(s.address)} ${copyBtn(s.address, "Sender")} ${addrLinks(s.address)}</td>
      <td><span class="badge ${badge}">${badge}</span></td>
      <td><input type="checkbox" data-addr="${s.address}" class="sender-enabled" ${s.enabled ? "checked" : ""}></td>
      <td class="num">${s.buy_weth}</td>
      <td class="num">${s.gas_gwei ?? "—"}</td>
      <td>
        <select class="sender-mode" data-addr="${s.address}">
          ${customOpt}${modeOpts}
        </select>
      </td>
      <td class="muted" title="${last}">${last}</td>
      <td class="row-actions">
        <button type="button" class="small edit-exit" data-addr="${s.address}">Exits</button>
        <button type="button" class="small del-sender" data-addr="${s.address}">Del</button>
      </td>`;
    tbody.appendChild(tr);
  }
  bindCopies(tbody);
  tbody.querySelectorAll(".sender-enabled").forEach((el) => {
    el.addEventListener("change", () => toggleSenderEnabled(el.dataset.addr, el.checked));
  });
  tbody.querySelectorAll(".edit-exit").forEach((el) => {
    el.addEventListener("click", () => openExitModal(el.dataset.addr));
  });
  tbody.querySelectorAll(".sender-mode").forEach((el) => {
    el.addEventListener("change", () => changeSenderMode(el.dataset.addr, el.value));
  });
  tbody.querySelectorAll(".del-sender").forEach((el) => {
    el.addEventListener("click", () => deleteSender(el.dataset.addr));
  });
  return senders;
}

async function loadHoppers() {
  const rows = await api("/hoppers");
  if (!shouldPaint("hoppers", rows)) return rows;
  const tbody = $("hoppers-table").querySelector("tbody");
  tbody.innerHTML = "";
  if (!rows.length) {
    const tr = document.createElement("tr");
    tr.innerHTML = `<td class="empty" colspan="5">No leftover watchers.</td>`;
    tbody.appendChild(tr);
    return rows;
  }
  for (const row of rows) {
    const tr = document.createElement("tr");
    tr.innerHTML = `
      <td class="addr">${addrCode(row.address)} ${copyBtn(row.address, "Hopper")} ${addrLinks(row.address)}</td>
      <td>${row.via}</td>
      <td class="num">${row.drip_eth}</td>
      <td class="muted">${ageLabel(row.created_at) || fmtTime(row.created_at)}</td>
      <td class="row-actions">
        <button type="button" class="small del-hopper" data-addr="${row.address}">Del</button>
      </td>`;
    tbody.appendChild(tr);
  }
  bindCopies(tbody);
  tbody.querySelectorAll(".del-hopper").forEach((el) => {
    el.addEventListener("click", () => deleteHopper(el.dataset.addr));
  });
  return rows;
}

async function loadEvents() {
  const rows = await api("/events");
  if (!shouldPaint("events", rows)) return;
  const list = $("event-log");
  list.innerHTML = "";
  const desk = rows.filter((event) => event.kind !== "buy_fail");
  for (const event of desk) {
    const li = document.createElement("li");
    li.className = `evt-${event.kind}`;
    li.textContent = `${fmtTime(event.at)}  ${event.message}`;
    list.appendChild(li);
  }
}

function txCell(hash) {
  if (!hash) return "—";
  return `${copyBtn(hash, "Tx")} <a href="${explorerTx(hash)}" target="_blank" rel="noreferrer">${shortAddr(hash)}</a>`;
}

async function loadPositions() {
  const data = await api("/positions");
  const fails = await api("/events?kind=buy_fail").catch(() => []);
  if (!shouldPaint("positions", { data, fails })) return;
  const tbody = $("positions-table").querySelector("tbody");
  tbody.innerHTML = "";
  if (!data.open.length) {
    const tr = document.createElement("tr");
    tr.innerHTML = `<td class="empty" colspan="6">No open bags.</td>`;
    tbody.appendChild(tr);
  }
  for (const p of data.open) {
    const mark = p.last_mark_price ?? p.entry_price;
    const unrealized = (mark - p.entry_price) * p.remaining_tokens;
    const pnl = p.realized_pnl_eth + unrealized;
    const tr = document.createElement("tr");
    tr.innerHTML = `
      <td class="addr">${addrCode(p.token)} ${copyBtn(p.token, "Token")} <a href="${gmgnToken(p.token)}" target="_blank" rel="noreferrer">gmgn</a></td>
      <td class="addr">${addrCode(p.sender)} ${copyBtn(p.sender, "Sender")}</td>
      <td class="num" title="last mark">${mark.toFixed(6)}</td>
      <td class="legs">${legsHtml(p.legs_fired)}</td>
      <td class="num ${pnlClass(pnl)}">${fmtEth(pnl)}</td>
      <td><button type="button" class="small flat-btn" data-id="${p.id}" ${p.manual_flat_requested ? "disabled" : ""}>${p.manual_flat_requested ? "Flat…" : "Flat"}</button></td>`;
    tbody.appendChild(tr);
  }
  bindCopies(tbody);
  tbody.querySelectorAll(".flat-btn").forEach((el) => {
    el.addEventListener("click", () => flatPosition(el.dataset.id));
  });

  const tape = $("tape-table").querySelector("tbody");
  tape.innerHTML = "";
  const closed = (data.recent || []).filter((row) => row.status === "closed");
  const failRows = (fails || []).map((event) => ({
    kind: "fail",
    at: event.at,
    token: (event.message.match(/0x[a-fA-F0-9]{40}/) || [""])[0],
    why: event.message,
    tx: (event.message.match(/tx=(0x[a-fA-F0-9]+)/) || [])[1] || null,
    pnl: null,
    hold: "—",
  }));
  const tradeRows = closed.map((p) => ({
    kind: p.realized_pnl_eth > 0 ? "win" : p.realized_pnl_eth < 0 ? "loss" : "flat",
    at: p.last_fill_at || p.opened_at,
    token: p.token,
    why: p.exit_reason || p.status,
    tx: p.exit_tx || p.entry_tx,
    pnl: p.realized_pnl_eth,
    hold: holdLabel(p.opened_at, p.last_fill_at),
    entry: p.entry_tx,
  }));
  const rows = [...failRows, ...tradeRows].sort((a, b) => new Date(b.at) - new Date(a.at));
  if (!rows.length) {
    const tr = document.createElement("tr");
    tr.innerHTML = `<td class="empty" colspan="7">No closed trades or failed buys yet.</td>`;
    tape.appendChild(tr);
  }
  for (const row of rows) {
    const tr = document.createElement("tr");
    if (row.kind === "fail") tr.className = "tape-fail";
    tr.innerHTML = `
      <td><span class="badge ${row.kind}">${row.kind}</span></td>
      <td class="addr">${row.token ? `${addrCode(row.token)} ${copyBtn(row.token, "Token")} <a href="${gmgnToken(row.token)}" target="_blank" rel="noreferrer">gmgn</a>` : "—"}</td>
      <td>${VENUE}</td>
      <td class="num ${pnlClass(row.pnl)}">${row.pnl == null ? "—" : fmtEth(row.pnl)}</td>
      <td class="muted">${row.hold}</td>
      <td class="muted" title="${row.why || ""}">${row.why || "—"}</td>
      <td class="mono">${txCell(row.tx)}</td>`;
    tape.appendChild(tr);
  }
  bindCopies(tape);
}

async function saveControl(patch) {
  const body = {
    armed: patch.armed ?? control.armed,
    killed: patch.killed ?? control.killed,
    defaults: {
      buy_weth: patch.buy_weth ?? control.defaults.buy_weth,
      gas_gwei: patch.gas_gwei ?? control.defaults.gas_gwei,
      exit: control.defaults.exit,
    },
    auto_arm_from_drips: patch.auto_arm_from_drips ?? control.auto_arm_from_drips,
  };
  control = await api("/control", { method: "PUT", body: JSON.stringify(body) });
  await loadHealth();
}

async function watchSender(armBot) {
  const address = parseAddress($("paste-sender").value);
  if (!address) {
    setPasteMsg("Need a 0x address (40 hex chars).", true);
    return;
  }
  try {
    const body = { ...senderForWrite(address), address, enabled: true };
    const saved = await api("/senders", { method: "POST", body: JSON.stringify(body) });
    let armedNow = false;
    if (armBot && !control.killed) {
      await saveControl({ armed: true });
      armedNow = true;
    }
    $("paste-sender").value = "";
    await refresh();
    if (armBot) {
      setPasteMsg(
        armedNow
          ? `Watching ${shortAddr(saved.address)}. Bot armed.`
          : `Watching ${shortAddr(saved.address)}. Kill is active, so bot stayed disarmed.`,
      );
    } else {
      setPasteMsg(`Watching ${shortAddr(saved.address)} without arming.`);
    }
  } catch (e) {
    setPasteMsg(e.message, true);
    await loadSenders();
  }
}

async function toggleHub(addr, enabled) {
  try {
    delete lastPaint.hubs;
    await api(`/hubs/${addr}`, {
      method: "PUT",
      body: JSON.stringify({ enabled }),
    });
    await loadHubs();
    toast(enabled ? "Hub watching" : "Hub off");
  } catch (e) {
    toast(e.message, true);
    delete lastPaint.hubs;
    await loadHubs();
  }
}

async function toggleWallet(addr, enabled) {
  try {
    delete lastPaint.wallets;
    await api(`/wallets/${addr}`, {
      method: "PUT",
      body: JSON.stringify({ enabled }),
    });
    await loadWallets();
    toast(enabled ? "Signing wallet on" : "Signing wallet off");
  } catch (e) {
    toast(e.message, true);
    delete lastPaint.wallets;
    await loadWallets();
  }
}

async function toggleSenderEnabled(addr, enabled) {
  try {
    const s = senders.find((x) => x.address.toLowerCase() === addr.toLowerCase());
    if (!s) return;
    delete lastPaint.senders;
    await api("/senders", { method: "POST", body: JSON.stringify({ ...s, enabled }) });
    await loadSenders();
    toast(enabled ? "Sender enabled" : "Sender disabled");
  } catch (e) {
    toast(e.message, true);
    delete lastPaint.senders;
    await loadSenders();
  }
}

async function changeSenderMode(addr, mode) {
  try {
    const s = senders.find((x) => x.address.toLowerCase() === addr.toLowerCase());
    if (!s || mode === "custom") return;
    delete lastPaint.senders;
    await api("/senders", {
      method: "POST",
      body: JSON.stringify({ ...s, mode }),
    });
    await loadSenders();
    toast(`Mode ${mode}`);
  } catch (e) {
    toast(e.message, true);
    delete lastPaint.senders;
    await loadSenders();
  }
}

async function deleteSender(addr) {
  if (!confirm(`Delete sender ${addr}?`)) return;
  try {
    delete lastPaint.senders;
    await api(`/senders/${addr}`, { method: "DELETE" });
    await loadSenders();
    toast("Sender deleted");
  } catch (e) {
    toast(e.message, true);
  }
}

async function deleteHopper(addr) {
  if (!confirm(`Delete leftover watcher ${addr}?`)) return;
  try {
    delete lastPaint.hoppers;
    await api(`/hoppers/${addr}`, { method: "DELETE" });
    await loadHoppers();
    toast("Leftover watcher deleted");
  } catch (e) {
    toast(e.message, true);
    delete lastPaint.hoppers;
    await loadHoppers();
  }
}

async function flatPosition(id) {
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

function openExitModal(addr) {
  const s = senders.find((x) => x.address.toLowerCase() === addr.toLowerCase());
  if (!s) return;
  editingSender = s;
  $("exit-addr").textContent = shortAddr(s.address);
  $("exit-json").value = JSON.stringify(s.exit, null, 2);
  $("exit-modal").showModal();
}

async function saveExitJson() {
  let exit;
  try {
    exit = JSON.parse($("exit-json").value);
  } catch (e) {
    toast(`Invalid exit JSON: ${e.message}`, true);
    return;
  }
  try {
    const body = { ...editingSender, exit, mode: "custom" };
    delete lastPaint.senders;
    await api("/senders", { method: "POST", body: JSON.stringify(body) });
    $("exit-modal").close();
    await loadSenders();
    toast("Exit profile saved");
  } catch (e) {
    toast(e.message, true);
  }
}

function openSenderModal() {
  $("sender-modal-title").textContent = "Add sender";
  $("sender-address").value = "";
  $("sender-enabled").checked = true;
  $("sender-buy").value = control?.defaults?.buy_weth ?? 0.05;
  $("sender-gas").value = "";
  $("sender-mode").value = "hybrid";
  $("sender-modal").showModal();
}

async function saveSenderModal() {
  try {
    const addr = $("sender-address").value.trim();
    const gasRaw = $("sender-gas").value.trim();
    const body = {
      address: addr,
      enabled: $("sender-enabled").checked,
      buy_weth: parseFloat($("sender-buy").value),
      gas_gwei: gasRaw === "" ? null : parseFloat(gasRaw),
      mode: $("sender-mode").value || "hybrid",
      exit: defaultExit(),
    };
    delete lastPaint.senders;
    await api("/senders", { method: "POST", body: JSON.stringify(body) });
    $("sender-modal").close();
    await loadSenders();
    toast("Sender saved");
  } catch (e) {
    toast(e.message, true);
  }
}

async function refresh() {
  try {
    const [, , , hubs, , firing, hoppers] = await Promise.all([
      loadControl(),
      loadHealth(),
      loadToday(),
      loadHubs(),
      loadWallets(),
      loadSenders(),
      loadHoppers(),
      loadPositions(),
      loadEvents(),
    ]);
    paintDeskMoving(hubs, hoppers, firing || senders);
    setPulse(`Updated ${new Date().toLocaleTimeString()}`);
  } catch (e) {
    setPulse(e.message, true);
  }
}

$("admin-token").value = localStorage.getItem(TOKEN_KEY) || "";
$("admin-token").addEventListener("change", () => {
  localStorage.setItem(TOKEN_KEY, $("admin-token").value.trim());
});

$("armed").addEventListener("change", async () => {
  try {
    await saveControl({ armed: $("armed").checked });
    toast($("armed").checked ? "Armed" : "Disarmed");
  } catch (e) {
    toast(e.message, true);
    await loadControl();
  }
});

$("kill").addEventListener("click", async () => {
  if (!confirm("Kill — stop new buys and flatten every open bag. Autoexit keeps running.")) return;
  try {
    await saveControl({ killed: true, armed: false });
    $("armed").checked = false;
    toast("Killed — flattening open bags", true);
    await loadHealth();
  } catch (e) {
    toast(e.message, true);
  }
});

$("unkill").addEventListener("click", async () => {
  if (!confirm("Clear the kill state? Sends remain blocked until you arm.")) return;
  try {
    await saveControl({ killed: false, armed: false });
    $("armed").checked = false;
    $("unkill").disabled = true;
    toast("Kill cleared; still disarmed");
    await loadHealth();
  } catch (e) {
    toast(e.message, true);
    await loadControl();
  }
});

$("gas-gwei").addEventListener("change", async () => {
  try {
    await saveControl({ gas_gwei: parseFloat($("gas-gwei").value) });
    toast("Gas updated");
  } catch (e) {
    toast(e.message, true);
  }
});

$("buy-weth").addEventListener("change", async () => {
  try {
    await saveControl({ buy_weth: parseFloat($("buy-weth").value) });
    toast("Default buy updated");
  } catch (e) {
    toast(e.message, true);
  }
});

$("auto-arm").addEventListener("change", async () => {
  try {
    await saveControl({ auto_arm_from_drips: $("auto-arm").checked });
    toast($("auto-arm").checked ? "Auto-arm enabled" : "Auto-arm disabled");
  } catch (e) {
    toast(e.message, true);
  }
});

$("watch-arm").addEventListener("click", () => watchSender(true));
$("watch-only").addEventListener("click", () => watchSender(false));
$("add-sender").addEventListener("click", openSenderModal);
$("exit-form").addEventListener("submit", (e) => {
  e.preventDefault();
  void saveExitJson();
});
$("exit-cancel").addEventListener("click", () => $("exit-modal").close());
$("sender-form").addEventListener("submit", (e) => {
  e.preventDefault();
  void saveSenderModal();
});
$("sender-cancel").addEventListener("click", () => $("sender-modal").close());

refresh();
setInterval(refresh, 4000);
