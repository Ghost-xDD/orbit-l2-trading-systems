const $ = (id) => document.getElementById(id);
const TOKEN_KEY = "desk_hopper_admin_token";

let control = null;
let health = null;
let hoppers = [];
let pointers = null;

const EVENT_LABELS = {
  rotate: "rotate",
  treasury: "promote treasury",
  operator: "promote operator",
  helper: "promote helper",
  smash: "smash candidate",
  native: "arm native",
  leftover: "arm leftover",
  lifi: "arm lifi",
  relay: "arm relay",
  manual: "arm you",
  arm: "arm",
  instant_buy: "Instant buy",
  pons_v1_buy: "Pons v1 buy",
  pons_v2_watch: "Pons v2 watched, not bought",
  add: "add",
  dump: "dump cluster",
  stealth_pending: "stealth-pending",
  skip: "skip",
  fail: "fail",
  kill: "kill",
  unkill: "unkill",
  disarm: "disarm",
};

function shortAddr(value) {
  if (!value || value === "none") return value || "—";
  if (value.length < 12) return value;
  return `${value.slice(0, 6)}…${value.slice(-4)}`;
}

function fmtEth(value) {
  if (value == null || Number.isNaN(value)) return "—";
  const sign = value > 0 ? "+" : "";
  return `${sign}${value.toFixed(4)}`;
}

function fmtBal(value) {
  if (value == null || Number.isNaN(value)) return "—";
  return `${value.toFixed(4)} ETH`;
}

function escapeHtml(value) {
  return String(value ?? "").replace(/[&<>"']/g, (ch) =>
    ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[ch],
  );
}

function fmtWeth(value) {
  if (value == null || Number.isNaN(value)) return "";
  return `${value.toFixed(4)} WETH`;
}

function addrCell(addr) {
  if (!addr || addr === "none" || addr === "—") return escapeHtml(addr || "—");
  const full = escapeHtml(addr);
  return `<span class="addr" title="${full}" data-copy="${full}"><code class="addr-code">${shortAddr(addr)}</code><button type="button" class="button button-small copy-btn" data-copy="${full}">copy</button></span>`;
}

function withCopyableAddrs(text) {
  return escapeHtml(text || "").replace(/0x[a-fA-F0-9]{40}/g, (addr) => addrCell(addr));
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

async function copyText(value) {
  if (!value) return;
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(value);
    } else if (!fallbackCopy(value)) {
      throw new Error("clipboard denied");
    }
    setStatus("copied");
  } catch (error) {
    setStatus(`copy failed: ${error.message}`, true);
  }
}

function fmtPct(value) {
  if (value == null || Number.isNaN(value)) return "—";
  return `${(value * 100).toFixed(1)}%`;
}

function fmtSubmitMs(value) {
  if (value == null || Number.isNaN(value)) return "—";
  return `${Math.round(value)} ms`;
}

function fmtEntryDelta(value) {
  if (value == null || Number.isNaN(value)) return "—";
  const rounded = Math.round(value * 10) / 10;
  return Number.isInteger(rounded) ? `+${rounded}` : `+${rounded.toFixed(1)}`;
}

function fmtUnix(value) {
  if (!value) return "—";
  const d = new Date(value * 1000);
  return Number.isNaN(d.getTime()) ? "—" : d.toLocaleTimeString();
}

function fmtQuiet(secs) {
  if (secs == null || Number.isNaN(secs)) return "—";
  if (secs <= 0) return "expired";
  const h = Math.floor(secs / 3600);
  const m = Math.floor((secs % 3600) / 60);
  return h > 0 ? `${h}h ${m}m` : `${m}m`;
}

function venueLabel(raw) {
  if (!raw) return "—";
  if (raw.startsWith("instant")) return "Instant";
  if (raw.startsWith("pons_v1")) return "Pons v1";
  if (raw.startsWith("pons_v2")) return "Pons v2 watched, not bought";
  return raw;
}

function parseAddress(raw, { allowEmpty = false } = {}) {
  const value = (raw || "").trim();
  if (!value && allowEmpty) return "";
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
  const armButton = $("arm-button");
  const killToggle = $("kill-toggle");

  let label = "DISARMED";
  let cls = "disarmed";
  if (control?.killed) {
    label = "KILLED";
    cls = "killed";
  } else if (health && !health.feed_healthy) {
    label = "FEED DOWN";
    cls = "feed-down";
  } else if (control?.armed) {
    label = "ARMED";
    cls = "armed";
  }
  word.textContent = label;
  word.className = `status-word ${cls}`;

  armButton.textContent = control?.armed ? "Disarm" : "Arm";
  armButton.disabled = Boolean(control?.killed);
  killToggle.textContent = control?.killed ? "Unkill" : "Kill";
  killToggle.className = `button ${control?.killed ? "button-warn" : "button-kill"}`;
}

function renderWalletPool() {
  const rows = health?.wallet_pool || [];
  const container = $("wallet-pool");
  const swapper = health?.swapper;
  const chips = [];
  if (swapper?.address) {
    chips.push(`
      <div class="wallet-chip swapper-chip">
        <span class="wallet-role">swapper</span>
        ${addrCell(swapper.address)}
        <span class="wallet-bal">${fmtBal(swapper.native_eth)}</span>
        <span class="wallet-weth">${fmtWeth(swapper.weth)}</span>
      </div>`);
  }
  for (const [index, row] of rows.entries()) {
    chips.push(`
      <div class="wallet-chip">
        <span class="wallet-role">hot ${index + 1}</span>
        ${addrCell(row.address)}
        <span class="wallet-bal">${fmtBal(row.native_eth)}</span>
        <span class="wallet-weth">${fmtWeth(row.weth)}</span>
        <span class="wallet-state ${row.busy ? "busy" : "free"}">${row.busy ? "in-flight" : "free"}</span>
        <span class="wallet-nonce">nonce ${row.nonce}</span>
      </div>`);
  }
  if (!chips.length) {
    container.textContent = "No wallets configured";
    return;
  }
  container.innerHTML = chips.join("");
}

const CUSTOM_MAX_LEGS = 3;
let customSaveQueue = Promise.resolve();

function showCustomExit() {
  const panel = $("custom-exit");
  if (!panel) return;
  const isCustom = (control?.mode || "") === "custom";
  panel.classList.toggle("hidden", !isCustom);
  if (isCustom) fillCustomExit(control?.defaults?.exit);
}

function fillCustomExit(exit) {
  if (!exit) return;
  const panel = $("custom-exit");
  if (!panel?.contains(document.activeElement)) {
    const legs = $("custom-exit-legs");
    legs.innerHTML = "";
    (exit.tp_legs || []).slice(0, CUSTOM_MAX_LEGS).forEach((leg, index) => {
      legs.appendChild(legRow(index, leg.sell_pct, leg.trigger_pct));
    });
    if (!legs.children.length) {
      legs.appendChild(legRow(0, 70, 18));
    }
  }
  syncUnfocused("custom-trail", exit.trailing_enabled ? exit.trail_pct : "");
  syncUnfocused("custom-stop", exit.hard_stop_pct == null ? "" : exit.hard_stop_pct);
  syncUnfocused(
    "custom-hold-min",
    exit.max_hold_secs == null ? "" : exit.max_hold_secs / 60,
  );
  syncUnfocused(
    "custom-tp1",
    exit.tp1_timeout_secs == null ? "" : exit.tp1_timeout_secs,
  );
}

function legRow(index, sell, trigger) {
  const wrap = document.createElement("div");
  wrap.className = "custom-exit-leg";
  wrap.innerHTML = `
    <label>Sell %
      <input type="number" class="custom-sell" step="1" min="0" value="${sell}">
    </label>
    <label>Trigger %
      <input type="number" class="custom-trigger" step="1" min="0" value="${trigger}">
    </label>
    <button type="button" class="button button-small custom-remove-leg">Remove</button>`;
  wrap.querySelector(".custom-remove-leg").addEventListener("click", () => {
    if ($("custom-exit-legs").children.length <= 1) return;
    wrap.remove();
    saveCustomExit();
  });
  wrap.querySelectorAll("input").forEach((input) => {
    input.addEventListener("change", saveCustomExit);
  });
  return wrap;
}

function optionalNumber(id) {
  const raw = $(id).value.trim();
  if (!raw) return null;
  const n = Number(raw);
  return Number.isFinite(n) ? n : null;
}

function readCustomExit() {
  const sells = [...document.querySelectorAll(".custom-sell")];
  const triggers = [...document.querySelectorAll(".custom-trigger")];
  const tp_legs = sells.map((input, i) => ({
    sell_pct: Number(input.value),
    trigger_pct: Number(triggers[i].value),
  }));
  const trail = optionalNumber("custom-trail");
  const holdMin = optionalNumber("custom-hold-min");
  return {
    tp_legs,
    trailing_enabled: trail != null && trail > 0,
    trail_pct: trail == null ? 0 : trail,
    max_hold_secs: holdMin == null ? null : holdMin * 60,
    hard_stop_pct: optionalNumber("custom-stop"),
    tp1_timeout_secs: optionalNumber("custom-tp1"),
  };
}

async function saveCustomExit() {
  if ((control?.mode || "") !== "custom") return;
  customSaveQueue = customSaveQueue.then(async () => {
    try {
      await saveDefaults({ mode: "custom", exit: readCustomExit() });
    } catch (error) {
      setStatus(error.message, true);
    }
  });
  await customSaveQueue;
}

async function onTpModeChange() {
  const mode = $("tp-mode").value;
  if (mode === "custom") {
    const exit = control?.defaults?.exit;
    if (!exit) {
      setStatus("Custom needs a current TP profile", true);
      return;
    }
    customSaveQueue = customSaveQueue.then(() => saveDefaults({ mode: "custom", exit })).catch((error) => {
      setStatus(error.message, true);
    });
    await customSaveQueue;
    return;
  }
  await saveDefaults({ mode });
}

function renderPointers() {
  if (!pointers) return;
  $("ptr-treasury").innerHTML = addrCell(pointers.treasury || "—");
  $("ptr-operator").innerHTML = addrCell(pointers.operator || "—");
  $("ptr-helper").innerHTML = pointers.helper ? addrCell(pointers.helper) : "none";
  renderPointerActivity("treasury", pointers.activity?.treasury);
  renderPointerActivity("operator", pointers.activity?.operator);
  renderPointerActivity("helper", pointers.activity?.helper);

  const row = $("candidate-row");
  if (pointers.candidate?.addr) {
    row.classList.remove("hidden");
    $("candidate-addr").innerHTML = addrCell(pointers.candidate.addr);
    $("candidate-meta").innerHTML = `from ${addrCell(pointers.candidate.from)} · unclassified smash`;
  } else {
    row.classList.add("hidden");
  }
}

function renderPointerActivity(role, activity) {
  $(`${role}-smash`).textContent = fmtUnix(activity?.last_smash_unix);
  $(`${role}-ea5`).textContent = fmtUnix(activity?.last_ea5ef189_unix);
  $(`${role}-fund`).textContent = fmtUnix(activity?.last_hopper_fund_unix);
}

function renderToday(today) {
  $("realized").textContent = fmtEth(today.realized_pnl_eth);
  $("unrealized").textContent = fmtEth(today.unrealized_pnl_eth);
  $("win-rate").textContent = fmtPct(today.win_rate);
  $("buys").textContent = today.buys;
  $("adds").textContent = today.adds ?? 0;
  $("buy-fails").textContent = today.buy_fails;
  $("dumps").textContent = today.dumps ?? 0;
  $("submit-ms").textContent = fmtSubmitMs(today.avg_detect_to_submit_ms);
  $("entry-delta").textContent = fmtEntryDelta(today.avg_entry_delta_blocks);
}

function renderPositions(data) {
  renderOpenPositions(data.open || []);
  renderRecentPositions(data.recent || []);
}

function positionPnl(position) {
  const mark = position.last_mark_price ?? position.entry_price;
  const unrealized = (mark - position.entry_price) * position.remaining_tokens;
  return position.realized_pnl_eth + unrealized;
}

function renderOpenPositions(open) {
  const tbody = $("positions-table").querySelector("tbody");
  tbody.innerHTML = "";
  if (!open.length) {
    const tr = document.createElement("tr");
    tr.innerHTML = `<td colspan="5" class="empty">No open positions</td>`;
    tbody.appendChild(tr);
    return;
  }
  for (const position of open) {
    const pnl = positionPnl(position);
    const tr = document.createElement("tr");
    tr.innerHTML = `
      <td>${addrCell(position.token)}</td>
      <td>${addrCell(position.sender)}</td>
      <td>${venueLabel(position.venue)}</td>
      <td class="num ${pnl > 0 ? "pos" : pnl < 0 ? "neg" : ""}">${fmtEth(pnl)}</td>
      <td><button type="button" class="button button-small button-kill flat" data-id="${position.id}" ${position.manual_flat_requested ? "disabled" : ""}>${position.manual_flat_requested ? "Flattening" : "Flatten"}</button></td>
    `;
    tbody.appendChild(tr);
  }
  tbody.querySelectorAll(".flat").forEach((button) => {
    button.addEventListener("click", () => flattenPosition(button.dataset.id));
  });
}

function renderRecentPositions(recent) {
  const tbody = $("recent-positions").querySelector("tbody");
  tbody.innerHTML = "";
  if (!recent.length) {
    const tr = document.createElement("tr");
    tr.innerHTML = `<td colspan="4" class="empty">No recent positions</td>`;
    tbody.appendChild(tr);
    return;
  }
  for (const position of recent) {
    const pnl = position.realized_pnl_eth;
    const tr = document.createElement("tr");
    tr.innerHTML = `
      <td>${addrCell(position.token)}</td>
      <td>${addrCell(position.sender)}</td>
      <td>${venueLabel(position.venue)}</td>
      <td class="num ${pnl > 0 ? "pos" : pnl < 0 ? "neg" : ""}">${fmtEth(pnl)}</td>
    `;
    tbody.appendChild(tr);
  }
}

function renderHoppers() {
  if (document.activeElement?.classList?.contains("hopper-size")) return;
  const tbody = $("hoppers-table").querySelector("tbody");
  tbody.innerHTML = "";
  const rows = [...hoppers].sort((a, b) => b.last_seen_unix - a.last_seen_unix);
  if (!rows.length) {
    const tr = document.createElement("tr");
    tr.innerHTML = `<td colspan="10" class="empty">No armed hoppers</td>`;
    tbody.appendChild(tr);
    return;
  }
  for (const hopper of rows) {
    const badge = hopper.source || "native";
    const ticker = hopper.new_ticker
      ? `<span class="badge ticker">new_ticker</span>`
      : "—";
    const tr = document.createElement("tr");
    tr.innerHTML = `
      <td>${addrCell(hopper.address)}</td>
      <td><span class="badge ${badge}">${badge}</span></td>
      <td>${fmtUnix(hopper.last_seen_unix)}</td>
      <td>${hopper.last_launch || "—"}</td>
      <td>${venueLabel(hopper.venue || hopper.last_launch || "")}</td>
      <td>${ticker}</td>
      <td><input type="number" class="hopper-size" data-addr="${hopper.address}" step="0.001" min="0" value="${hopper.buy_weth}" title="Per-hopper size override"></td>
      <td><label><input type="checkbox" class="hopper-enabled" data-addr="${hopper.address}" ${hopper.enabled ? "checked" : ""}> <span class="toggle-state ${hopper.enabled ? "on" : "off"}">${hopper.enabled ? "on" : "off"}</span></label></td>
      <td class="muted">${fmtQuiet(hopper.ttl_remaining_secs)}</td>
      <td><button type="button" class="button button-small drop" data-addr="${hopper.address}">Force-drop</button></td>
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
    container.innerHTML = `<div class="empty">No rail yet</div>`;
    return;
  }
  container.innerHTML = events
    .map(
      (event) => `
      <div class="event-row">
        <span class="event-time">${event.at.slice(11, 19)}</span>
        <span class="event-kind">${EVENT_LABELS[event.kind] || event.kind}</span>
        <span class="event-msg">${withCopyableAddrs(event.message)}</span>
      </div>`,
    )
    .join("");
}

async function loadControl() {
  control = await api("/control");
  syncUnfocused("buy-weth", control.defaults.buy_weth);
  syncUnfocused("add-weth", control.defaults.add_weth);
  syncUnfocused("gas-gwei", control.defaults.gas_gwei);
  syncUnfocused("ttl-secs", String(control.defaults.ttl_secs));
  syncUnfocused("dump-threshold", control.defaults.dump_threshold);
  syncUnfocused("tp-mode", control.mode || "hybrid");
  showCustomExit();
}

function syncUnfocused(id, value) {
  const el = $(id);
  if (!el || document.activeElement === el) return;
  el.value = value;
}

async function loadHealth() {
  health = await api("/health");
  renderStatus();
  renderWalletPool();
}

async function loadPointers() {
  pointers = await api("/pointers");
  renderPointers();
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
  setPasteMessage(
    armBotAfter
      ? `Watching ${shortAddr(address)} and armed.`
      : `Watching ${shortAddr(address)} only.`,
  );
  await refresh();
}

async function overridePointer(role) {
  const field = $(`override-${role}`);
  const allowEmpty = role === "helper";
  const parsed = parseAddress(field.value, { allowEmpty });
  if (parsed === null) {
    setStatus("Pointer override needs a 0x address.", true);
    return;
  }
  await api("/pointers", {
    method: "PUT",
    body: JSON.stringify({
      role,
      address: parsed === "" ? null : parsed,
    }),
  });
  field.value = "";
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
  await api(`/positions/${id}/flat`, { method: "POST" });
  await refresh();
}

async function refresh() {
  try {
    await loadControl();
    await Promise.all([
      loadHealth(),
      loadPointers(),
      loadToday(),
      loadHoppers(),
      loadPositions(),
      loadEvents(),
    ]);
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
$("add-weth").addEventListener("change", () => saveDefaults({ add_weth: Number($("add-weth").value) }));
$("gas-gwei").addEventListener("change", () => saveDefaults({ gas_gwei: Number($("gas-gwei").value) }));
$("ttl-secs").addEventListener("change", () => saveDefaults({ ttl_secs: Number($("ttl-secs").value) }));
$("dump-threshold").addEventListener("change", () =>
  saveDefaults({ dump_threshold: Number($("dump-threshold").value) }),
);
$("tp-mode").addEventListener("change", () => onTpModeChange());
$("custom-add-leg").addEventListener("click", () => {
  const legs = $("custom-exit-legs");
  if (legs.children.length >= CUSTOM_MAX_LEGS) return;
  legs.appendChild(legRow(legs.children.length, 25, 73));
  saveCustomExit();
});
["custom-trail", "custom-stop", "custom-hold-min", "custom-tp1"].forEach((id) => {
  $(id).addEventListener("change", saveCustomExit);
});
$("watch-arm").addEventListener("click", () => watchHopper(true));
$("watch-only").addEventListener("click", () => watchHopper(false));
$("paste-hopper").addEventListener("keydown", (event) => {
  if (event.key === "Enter") watchHopper(true);
});
document.querySelectorAll("[data-override]").forEach((button) => {
  button.addEventListener("click", () => overridePointer(button.dataset.override));
});

document.addEventListener("click", (event) => {
  const target = event.target.closest("[data-copy]");
  if (!target) return;
  event.preventDefault();
  copyText(target.dataset.copy);
});

refresh();
setInterval(refresh, 4000);
