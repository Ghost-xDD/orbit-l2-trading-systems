const $ = (id) => document.getElementById(id);
const TOKEN_KEY = "dafc_hopper_admin_token";

let control = null;
let health = null;
let hoppers = [];

const EVENT_LABELS = {
  native_dist: "nativeDist",
  collect_native: "collectNative",
  arm: "arm",
  fade: "fade",
  instant_buy: "Instant buy",
  pons_v1_buy: "Pons v1 buy",
  pons_v2_watch: "Pons v2 watched, not bought",
  skip: "skip",
  fail: "fail",
  kill: "kill",
  unkill: "unkill",
  disarm: "disarm",
};

function shortAddr(value) {
  if (!value || value.length < 12) return value || "—";
  return `${value.slice(0, 6)}…${value.slice(-4)}`;
}

function fmtEth(value) {
  if (value == null || Number.isNaN(value)) return "—";
  const sign = value > 0 ? "+" : "";
  return `${sign}${value.toFixed(4)}`;
}

function fmtBal(value) {
  if (value == null || Number.isNaN(value)) return "—";
  return value.toFixed(4);
}

function copyAddress(address, button) {
  if (!address) return;
  const done = () => {
    if (!button) return;
    button.textContent = "Copied";
    setTimeout(() => {
      button.textContent = "Copy";
    }, 1200);
  };
  if (navigator.clipboard && window.isSecureContext) {
    navigator.clipboard.writeText(address).then(done).catch(() => fallbackCopy(address, done));
    return;
  }
  fallbackCopy(address, done);
}

function fallbackCopy(address, done) {
  const field = document.createElement("textarea");
  field.value = address;
  field.setAttribute("readonly", "");
  field.style.position = "fixed";
  field.style.left = "-9999px";
  document.body.appendChild(field);
  field.select();
  try {
    document.execCommand("copy");
    done();
  } finally {
    field.remove();
  }
}

function walletCard(kind, address, balancesHtml, metaHtml) {
  return `
    <div class="wallet-row">
      <div class="wallet-kind">${kind}</div>
      <div class="wallet-addr-row">
        <code class="wallet-addr" title="${address}">${address}</code>
        <button type="button" class="button copy-addr" data-addr="${address}">Copy</button>
      </div>
      <div class="wallet-bals">${balancesHtml}</div>
      <div class="wallet-meta">${metaHtml}</div>
    </div>
  `;
}

function fmtPct(value) {
  if (value == null || Number.isNaN(value)) return "—";
  return `${(value * 100).toFixed(1)}%`;
}

function fmtSubmitMs(value) {
  if (value == null || Number.isNaN(value)) return "—";
  return `${Math.round(value)} ms`;
}

function fmtUnix(value) {
  if (!value) return "—";
  const d = new Date(value * 1000);
  return Number.isNaN(d.getTime()) ? "—" : d.toLocaleTimeString();
}

function venueLabel(raw) {
  if (!raw) return "—";
  if (raw.startsWith("instant")) return "Instant";
  if (raw.startsWith("pons_v1")) return "Pons v1";
  if (raw.startsWith("pons_v2")) return "Pons v2";
  return raw;
}

function badgeLabel(source) {
  return source === "manual" ? "you" : "rail";
}

function parseAddress(raw) {
  const value = (raw || "").trim();
  return /^0x[0-9a-fA-F]{40}$/.test(value) ? value : null;
}

function authHeaders(withJson) {
  const headers = {};
  if (withJson) headers["Content-Type"] = "application/json";
  const token = $("admin-token").value.trim();
  if (token) headers.Authorization = `Bearer ${token}`;
  return headers;
}

async function api(path, opts = {}) {
  const response = await fetch(path, {
    ...opts,
    headers: { ...authHeaders(Boolean(opts.body)), ...(opts.headers || {}) },
  });
  if (!response.ok) {
    let message = response.statusText;
    try {
      const body = await response.json();
      if (body.error) message = body.error;
    } catch (_) {}
    throw new Error(`${response.status}: ${message}`);
  }
  if (response.status === 204) return null;
  return response.json();
}

function setStatus(message, isError = false) {
  const el = $("status");
  el.textContent = message;
  el.className = isError ? "footer error" : "footer";
}

function setPasteMessage(message, isError = false) {
  const el = $("paste-msg");
  el.textContent = message;
  el.className = isError ? "hero-msg error" : "hero-msg";
}

function renderStatus() {
  const word = $("status-word");
  const basePill = $("base-pill");
  const armButton = $("arm-button");
  const killToggle = $("kill-toggle");

  let label = "DISARMED";
  let cls = "disarmed";
  if (control?.killed) {
    label = "KILLED";
    cls = "killed";
  } else if (health && !health.feed_healthy) {
    label = "FEED DOWN (RH)";
    cls = "feed-down";
  } else if (control?.armed) {
    label = "ARMED";
    cls = "armed";
  }
  word.textContent = label;
  word.className = `status-word ${cls}`;

  basePill.textContent = health?.base_feed_healthy ? "Base feed up" : "Base feed down";
  basePill.className = `chain-pill ${health?.base_feed_healthy ? "up" : "down"}`;

  armButton.textContent = control?.armed ? "Disarm" : "Arm";
  armButton.disabled = Boolean(control?.killed);
  killToggle.textContent = control?.killed ? "Unkill" : "Kill";
  killToggle.className = `button ${control?.killed ? "button-warn" : "button-kill"}`;
}

function renderWalletPool() {
  const rows = health?.wallet_pool || [];
  const swapper = health?.swapper;
  const container = $("wallet-pool");
  const cards = [];
  for (const row of rows) {
    cards.push(walletCard(
      "hot",
      row.address,
      `<span>ETH <strong>${fmtBal(row.native_eth)}</strong></span><span>WETH <strong>${fmtBal(row.weth)}</strong></span>`,
      `<span class="wallet-state ${row.busy ? "busy" : "free"}">${row.busy ? "busy" : "free"}</span><span class="wallet-nonce">nonce ${row.nonce}</span>`,
    ));
  }
  if (swapper?.address) {
    cards.push(walletCard(
      "swapper",
      swapper.address,
      `<span>ETH <strong>${fmtBal(swapper.native_eth)}</strong></span><span class="wallet-note">Instant float</span>`,
      `<span class="wallet-nonce">V4</span>`,
    ));
  }
  if (!cards.length) {
    container.textContent = "No wallets configured";
    return;
  }
  container.innerHTML = cards.join("");
  container.querySelectorAll(".copy-addr").forEach((button) => {
    button.addEventListener("click", () => copyAddress(button.dataset.addr, button));
  });
}

function renderToday(today) {
  $("realized").textContent = fmtEth(today.realized_pnl_eth);
  $("unrealized").textContent = fmtEth(today.unrealized_pnl_eth);
  $("win-rate").textContent = fmtPct(today.win_rate);
  $("buys").textContent = today.buys;
  $("buy-fails").textContent = today.buy_fails;
  $("fades").textContent = today.fades ?? 0;
  $("submit-ms").textContent = fmtSubmitMs(today.avg_detect_to_submit_ms);
}

function renderPositions(data) {
  const tbody = $("positions-table").querySelector("tbody");
  tbody.innerHTML = "";
  if (!data.open.length) {
    const tr = document.createElement("tr");
    tr.innerHTML = `<td colspan="7" class="empty">No open positions</td>`;
    tbody.appendChild(tr);
    return;
  }
  for (const position of data.open) {
    const mark = position.last_mark_price ?? position.entry_price;
    const unrealized = (mark - position.entry_price) * position.remaining_tokens;
    const pnl = position.realized_pnl_eth + unrealized;
    const tr = document.createElement("tr");
    tr.innerHTML = `
      <td class="mono" title="${position.token}">${shortAddr(position.token)}</td>
      <td class="mono" title="${position.sender}">${shortAddr(position.sender)}</td>
      <td>${venueLabel(position.venue)}</td>
      <td class="num">${mark?.toFixed?.(6) ?? "—"}</td>
      <td class="mono">${(position.legs_fired || []).map((f) => (f ? "●" : "○")).join(" ") || "—"}</td>
      <td class="num ${pnl > 0 ? "pos" : pnl < 0 ? "neg" : ""}">${fmtEth(pnl)}</td>
      <td><button type="button" class="button button-small button-kill flat" data-id="${position.id}" ${position.manual_flat_requested ? "disabled" : ""}>${position.manual_flat_requested ? "Flattening" : "Flatten"}</button></td>
    `;
    tbody.appendChild(tr);
  }
  tbody.querySelectorAll(".flat").forEach((button) => {
    button.addEventListener("click", () => flattenPosition(button.dataset.id));
  });
}

function renderHoppers() {
  const tbody = $("hoppers-table").querySelector("tbody");
  tbody.innerHTML = "";
  const rows = [...hoppers].sort((a, b) => b.last_seen_unix - a.last_seen_unix);
  if (!rows.length) {
    const tr = document.createElement("tr");
    tr.innerHTML = `<td colspan="9" class="empty">No watched hoppers</td>`;
    tbody.appendChild(tr);
    return;
  }
  for (const hopper of rows) {
    const badge = badgeLabel(hopper.source);
    const tr = document.createElement("tr");
    tr.innerHTML = `
      <td class="mono" title="${hopper.address}">${shortAddr(hopper.address)}</td>
      <td><span class="badge ${badge}">${badge}</span></td>
      <td>${String(hopper.chain || "rh").toUpperCase()}</td>
      <td>${fmtUnix(hopper.last_seen_unix)}</td>
      <td>${hopper.last_launch || "—"}</td>
      <td>${venueLabel(hopper.last_launch || "")}</td>
      <td><label><input type="checkbox" class="hopper-enabled" data-addr="${hopper.address}" ${hopper.enabled ? "checked" : ""}> <span class="toggle-state ${hopper.enabled ? "on" : "off"}">${hopper.enabled ? "on" : "off"}</span></label></td>
      <td class="num"><input type="number" class="hopper-size" data-addr="${hopper.address}" min="0" step="0.001" value="${hopper.buy_weth ?? ""}"></td>
      <td><button type="button" class="button button-small drop" data-addr="${hopper.address}">Drop</button></td>
    `;
    tbody.appendChild(tr);
  }
  tbody.querySelectorAll(".hopper-enabled").forEach((input) => {
    input.addEventListener("change", () =>
      saveHopper(input.dataset.addr, { enabled: input.checked }),
    );
  });
  tbody.querySelectorAll(".hopper-size").forEach((input) => {
    input.addEventListener("change", () =>
      saveHopper(input.dataset.addr, { buy_weth: Number(input.value) }),
    );
  });
  tbody.querySelectorAll(".drop").forEach((button) => {
    button.addEventListener("click", () => dropHopper(button.dataset.addr));
  });
}

function renderEvents(events) {
  const container = $("event-log");
  if (!events.length) {
    container.innerHTML = `<div class="empty">No events yet</div>`;
    return;
  }
  container.innerHTML = events
    .map((event) => `
      <div class="event-row">
        <span class="event-time">${event.at.slice(11, 19)}</span>
        <span class="event-kind">${EVENT_LABELS[event.kind] || event.kind}</span>
        <span class="event-msg">${event.message}</span>
      </div>
    `)
    .join("");
}

async function loadControl() {
  control = await api("/control");
  syncUnfocused("buy-weth", control.defaults.buy_weth);
  syncUnfocused("gas-gwei", control.defaults.gas_gwei);
  syncUnfocused("ttl-secs", String(control.defaults.ttl_secs));
  syncUnfocused("tp-mode", control.mode || "custom");
}

function syncUnfocused(id, value) {
  const el = $(id);
  if (document.activeElement === el) return;
  el.value = value;
}

async function loadHealth() {
  health = await api("/health");
  renderStatus();
  renderWalletPool();
}

async function loadToday() {
  renderToday(await api("/analytics/today"));
}

async function loadHoppers() {
  hoppers = await api("/hoppers");
  renderHoppers();
}

async function loadPositions() {
  renderPositions(await api("/positions"));
}

async function loadEvents() {
  renderEvents(await api("/events"));
}

async function saveDefaults(patch) {
  await api("/defaults", {
    method: "PUT",
    body: JSON.stringify(patch),
  });
  await refresh();
}

async function toggleArm() {
  if (control?.killed) {
    setStatus("Clear kill before arming", true);
    return;
  }
  await api(control?.armed ? "/disarm" : "/arm", { method: "POST" });
  await refresh();
}

async function toggleKill() {
  if (!control?.killed) {
    if (!confirm("Kill — stop new buys and flatten every open bag. Autoexit keeps running.")) return;
  }
  await api(control?.killed ? "/unkill" : "/kill", { method: "POST" });
  await refresh();
}

async function watchHopper(armBotAfter) {
  const address = parseAddress($("paste-hopper").value);
  if (!address) {
    setPasteMessage("Need a 0x address.", true);
    return;
  }
  await api("/hoppers", {
    method: "POST",
    body: JSON.stringify({ address, arm_bot: armBotAfter }),
  });
  $("paste-hopper").value = "";
  setPasteMessage(armBotAfter ? `Watching ${shortAddr(address)} and armed.` : `Watching ${shortAddr(address)} only.`);
  await refresh();
}

async function dropHopper(address) {
  await api(`/hoppers/${encodeURIComponent(address)}`, { method: "DELETE" });
  await refresh();
}

async function saveHopper(address, patch) {
  await api(`/hoppers/${encodeURIComponent(address)}`, {
    method: "PUT",
    body: JSON.stringify(patch),
  });
  await refresh();
}

async function flattenPosition(id) {
  try {
    await api(`/positions/${id}/flat`, { method: "POST" });
    await refresh();
  } catch (e) {
    setStatus(e.message, true);
    await refresh();
  }
}

async function refresh() {
  try {
    await loadControl();
    await Promise.all([loadHealth(), loadToday(), loadHoppers(), loadPositions(), loadEvents()]);
    setStatus("live");
  } catch (error) {
    setStatus(error.message, true);
  }
}

$("admin-token").value = localStorage.getItem(TOKEN_KEY) || "";
$("admin-token").addEventListener("input", () => {
  localStorage.setItem(TOKEN_KEY, $("admin-token").value.trim());
});
$("admin-token").addEventListener("change", () => {
  localStorage.setItem(TOKEN_KEY, $("admin-token").value.trim());
  refresh();
});
$("arm-button").addEventListener("click", toggleArm);
$("kill-toggle").addEventListener("click", toggleKill);
$("buy-weth").addEventListener("change", () => saveDefaults({ buy_weth: Number($("buy-weth").value) }));
$("gas-gwei").addEventListener("change", () => saveDefaults({ gas_gwei: Number($("gas-gwei").value) }));
$("ttl-secs").addEventListener("change", () => saveDefaults({ ttl_secs: Number($("ttl-secs").value) }));
$("tp-mode").addEventListener("change", () => saveDefaults({ mode: $("tp-mode").value }));
$("watch-arm").addEventListener("click", () => watchHopper(true));
$("watch-only").addEventListener("click", () => watchHopper(false));
$("paste-hopper").addEventListener("keydown", (event) => {
  if (event.key === "Enter") watchHopper(true);
});

refresh();
setInterval(refresh, 4000);
