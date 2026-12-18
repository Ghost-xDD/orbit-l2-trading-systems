const $ = (id) => document.getElementById(id);

const TOKEN_KEY = "pons_grad_admin_token";
const EXPLORER_KEY = "pons_grad_explorer";
const LIVE_TAB_KEY = "pons_grad_live_tab";
const EXPLORERS = {
  blockscout: "https://robinhoodchain.blockscout.com",
  "rh-scan": "https://rh-scan.com",
};
const GMGN = "https://gmgn.ai/robinhood/token/";

function explorerBase() {
  const v = localStorage.getItem(EXPLORER_KEY) || "blockscout";
  return EXPLORERS[v] || EXPLORERS.blockscout;
}
function explorerAddr(addr) { return `${explorerBase()}/address/${addr}`; }
function explorerToken(addr) { return `${explorerBase()}/token/${addr}`; }
function explorerTx(hash) { return `${explorerBase()}/tx/${hash}`; }
function gmgnToken(addr) { return `${GMGN}${addr}`; }

let state = null;
let toastTimer = 0;

function shortAddr(value) {
  if (!value || value.length < 12) return value || "—";
  return `${value.slice(0, 6)}…${value.slice(-4)}`;
}

function fmtEth(value) {
  if (value == null || Number.isNaN(value)) return "—";
  return value.toFixed(4);
}

function fmtPct(value) {
  if (value == null || Number.isNaN(value)) return "—";
  return `${value.toFixed(2)}%`;
}

function fmtUnix(value) {
  if (!value) return "—";
  const d = new Date(value * 1000);
  return Number.isNaN(d.getTime()) ? "—" : d.toLocaleTimeString();
}

function fmtAge(secs) {
  if (secs == null || secs < 0) return "—";
  if (secs < 60) return `${secs}s`;
  if (secs < 3600) return `${Math.floor(secs / 60)}m`;
  return `${Math.floor(secs / 3600)}h`;
}

function fmtHold(secs) {
  if (secs == null) return "—";
  if (secs < 60) return `${secs}s`;
  if (secs < 3600) return `${Math.floor(secs / 60)}m ${secs % 60}s`;
  return `${Math.floor(secs / 3600)}h ${Math.floor((secs % 3600) / 60)}m`;
}

function statusClass(word) {
  const w = (word || "").toLowerCase();
  if (w === "armed") return "armed";
  if (w === "killed") return "killed";
  if (w === "feed down") return "feed-down";
  return "disarmed";
}

function addrCode(addr) {
  return `<code title="${addr}">${shortAddr(addr)}</code>`;
}

function copyBtn(value, label) {
  return `<button type="button" class="small copy-btn" data-copy="${value}" data-label="${label}">copy</button>`;
}

function tokenLinks(addr) {
  return `<span class="links"><a href="${gmgnToken(addr)}" target="_blank" rel="noreferrer">gmgn</a><a href="${explorerToken(addr)}" target="_blank" rel="noreferrer">explorer</a></span>`;
}

function walletLinks(addr) {
  return `<span class="links"><a href="${explorerAddr(addr)}" target="_blank" rel="noreferrer">explorer</a></span>`;
}

function tokenCell(addr) {
  return `<span class="addr">${addrCode(addr)} ${copyBtn(addr, "Address")} ${tokenLinks(addr)}</span>`;
}

function walletCell(addr) {
  return `<span class="addr">${addrCode(addr)} ${copyBtn(addr, "Address")} ${walletLinks(addr)}</span>`;
}

function txCell(hash) {
  if (!hash) return "—";
  return `<span class="addr">${copyBtn(hash, "Tx")} <a href="${explorerTx(hash)}" target="_blank" rel="noreferrer">${shortAddr(hash)}</a></span>`;
}

function bindCopies(root) {
  root.querySelectorAll(".copy-btn").forEach((el) => {
    el.addEventListener("click", () => copyText(el.dataset.copy));
  });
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

async function copyText(value) {
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(value);
    } else if (fallbackCopy(value)) {
      toast("copied");
      return;
    } else {
      throw new Error("clipboard denied");
    }
    toast("copied");
  } catch (error) {
    toast(`Copy failed: ${error.message}`, true);
  }
}

function authHeaders() {
  const token = localStorage.getItem(TOKEN_KEY) || $("admin-token").value.trim();
  if (!token) return {};
  return { Authorization: `Bearer ${token}` };
}

async function api(path, options = {}) {
  const response = await fetch(path, {
    ...options,
    headers: {
      ...(options.body ? { "Content-Type": "application/json" } : {}),
      ...authHeaders(),
      ...(options.headers || {}),
    },
  });
  if (response.status === 204) return null;
  if (!response.ok) {
    const body = await response.json().catch(() => ({}));
    if (response.status === 401) {
      toast("admin token", true);
      throw new Error("admin token");
    }
    if (response.status === 409 && body.error) {
      toast(body.error, true);
      throw new Error(body.error);
    }
    const msg = body.error || `HTTP ${response.status}`;
    toast(msg, true);
    throw new Error(msg);
  }
  return response.json();
}

function renderStatus() {
  const word = state.status;
  const el = $("status-word");
  el.textContent = word;
  el.className = `status-word ${statusClass(word)}`;

  const bar = $("top-bar");
  bar.classList.toggle("killed-bar", state.killed);
}

function syncControls(force = false) {
  const armed = $("armed");
  if (force || document.activeElement !== armed) {
    armed.checked = state.armed;
  }
  armed.disabled = state.killed;

  const sizeInput = $("size-eth");
  if (force || document.activeElement !== sizeInput) {
    sizeInput.value = state.size_eth;
  }

  const gasInput = $("gas-gwei");
  if (force || document.activeElement !== gasInput) {
    gasInput.value = state.gas_gwei;
  }
}

function renderControls() {
  syncControls(false);
}

function revertControls() {
  if (!state) return;
  syncControls(true);
}

function renderToday() {
  const today = state.today || {};
  $("realized").textContent = fmtEth(today.realized_eth);
  $("unrealized").textContent = fmtEth(today.unrealized_eth);
  $("buys").textContent = today.buys != null ? String(today.buys) : "—";
  $("skips").textContent = today.skips != null ? String(today.skips) : "—";
  const ms = today.detect_to_submit_ms;
  $("latency").textContent = ms != null ? `${ms} ms` : "—";
}

function renderWallets() {
  const row = $("wallet-row");
  const wallets = state.wallets || [];
  if (!wallets.length) {
    row.innerHTML = `<div class="empty">No wallets</div>`;
    return;
  }
  row.innerHTML = wallets
    .map((w) => {
      const others = wallets.filter((o) => o.address !== w.address);
      const status = w.in_flight ? "in-flight" : "free";
      const nonce = w.nonce != null ? String(w.nonce) : "—";
      const seedHtml = `<span class="wallet-seeded ${w.seeded ? "yes" : "no"}">${
        w.seeded ? "seeded" : "unseeded"
      }</span>`;
      const sweepHtml =
        others.length > 0
          ? `<div class="sweep-row" data-from="${w.address}">
              <select class="sweep-dest" aria-label="Sweep destination">
                ${others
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
      const swapperCard = w.swapper
        ? `<div class="cap-card" data-swapper="${w.swapper}">
        <div class="addr-row">${addrCode(w.swapper)} ${copyBtn(w.swapper, "Address")} ${walletLinks(w.swapper)}</div>
        <div class="hero">${fmtEth(w.swapper_eth ?? 0)} ETH</div>
        <div class="sub">${w.swapper_label || "Grad swapper"} · Holds the buy float. Not a hub. Not a treasury.</div>
      </div>`
        : "";
      return `
      <div class="cap-card" data-addr="${w.address}">
        <div class="addr-row">${addrCode(w.address)} ${copyBtn(w.address, "Address")} ${walletLinks(w.address)}</div>
        <div class="hero">${fmtEth(w.eth)} ETH</div>
        <div class="sub">${w.label || "wallet"} · ${status} · nonce ${nonce} ${seedHtml}</div>
        <p class="sub">Signs. Pays gas. Owns the grad swapper.</p>
        <label class="toggle"><input type="checkbox" class="wallet-enabled" data-addr="${w.address}" ${w.enabled ? "checked" : ""}> Enabled</label>
        ${sweepHtml}
      </div>${swapperCard}`;
    })
    .join("");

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
  bindCopies(row);
}

function liveTab() {
  return localStorage.getItem(LIVE_TAB_KEY) === "curve" ? "curve" : "grads";
}

function setLiveTab(tab) {
  localStorage.setItem(LIVE_TAB_KEY, tab === "curve" ? "curve" : "grads");
  if (state) renderGrads();
}

function renderGrads() {
  const body = $("grads-body");
  const all = state.live_grads || [];
  const curve = all.filter((g) => g.phase === "curve");
  const grads = all.filter((g) => g.phase !== "curve");
  const tab = liveTab();
  const rows = tab === "curve" ? curve : grads;

  $("curve-count").textContent = String(curve.length);
  $("grads-count").textContent = String(grads.length);
  $("live-tab-curve").setAttribute("aria-selected", tab === "curve" ? "true" : "false");
  $("live-tab-grads").setAttribute("aria-selected", tab === "grads" ? "true" : "false");

  if (!rows.length) {
    const empty = tab === "curve" ? "No curve launches" : "No live grads";
    body.innerHTML = `<tr><td colspan="6" class="empty">${empty}</td></tr>`;
    return;
  }
  body.innerHTML = rows
    .map(
      (g) => `
      <tr>
        <td class="addr">${tokenCell(g.token)}</td>
        <td>${g.pair || "—"}</td>
        <td>${fmtUnix(g.launched_at)}</td>
        <td>${fmtAge(g.age_secs)}</td>
        <td>${g.cache_hit ? "hit" : "miss"}</td>
        <td><span class="phase-pill ${g.phase}">${g.phase}</span></td>
      </tr>`
    )
    .join("");
  bindCopies(body);
}

function renderOpen() {
  const row = $("open-row");
  const positions = state.open_positions || [];
  if (!positions.length) {
    row.innerHTML = `<div class="empty">No open positions</div>`;
    return;
  }
  row.innerHTML = positions
    .map((p) => {
      const pctClass = p.pnl_pct >= 0 ? "positive" : "negative";
      const barPct = p.original_tokens > 0
        ? Math.min(100, (p.remaining_tokens / p.original_tokens) * 100)
        : 0;
      return `
      <div class="open-card" data-id="${p.id}">
        <div class="addr-row">${tokenCell(p.token)}</div>
        <div class="sub">Wallet ${walletCell(p.sender)}</div>
        <div class="pnl-line ${pctClass}">${fmtPct(p.pnl_pct)} · ${fmtEth(p.unrealized_pnl_eth)} ETH</div>
        <div class="sub">Remaining ${fmtEth(p.remaining_tokens)} · entry ${fmtEth(p.entry_price)} · mark ${fmtEth(p.last_mark_price)}</div>
        <div class="pills">
          <span class="pill ${p.seatbelt_fired ? "on" : ""}">seatbelt</span>
          <span class="pill">metro ${p.metro_peels}</span>
          <span class="pill ${p.trail_armed ? "on" : ""}">trail</span>
        </div>
        <div class="bar-track"><div class="bar-fill" style="width:${barPct}%"></div></div>
        <button type="button" class="flat-btn small flat-row" data-id="${p.id}">Flat</button>
      </div>`;
    })
    .join("");

  row.querySelectorAll(".flat-row").forEach((btn) => {
    btn.addEventListener("click", () => flatPosition(btn.dataset.id));
  });
  bindCopies(row);
}

function renderTape() {
  const body = $("tape-body");
  const tape = state.recent_tape || [];
  if (!tape.length) {
    body.innerHTML = `<tr><td colspan="6" class="empty">No tape yet</td></tr>`;
    return;
  }
  body.innerHTML = tape
    .map(
      (r) => `
      <tr>
        <td class="addr">${tokenCell(r.token)}</td>
        <td class="addr">${walletCell(r.sender)}</td>
        <td>${fmtEth(r.pnl_eth)}</td>
        <td>${fmtHold(r.hold_secs)}</td>
        <td>${r.why || "—"}</td>
        <td>${txCell(r.tx_hash)}</td>
      </tr>`
    )
    .join("");
  bindCopies(body);
}

function renderSkips() {
  const list = $("skip-log");
  const skips = state.skip_tape || [];
  if (!skips.length) {
    list.innerHTML = `<li class="empty">No skips</li>`;
    return;
  }
  list.innerHTML = skips.map((reason) => `<li>${reason}</li>`).join("");
}

function render() {
  if (!state) return;
  renderStatus();
  renderControls();
  renderToday();
  renderWallets();
  renderGrads();
  renderOpen();
  renderTape();
  renderSkips();
}

async function poll() {
  try {
    const res = await fetch("/state");
    if (!res.ok) throw new Error("poll failed");
    state = await res.json();
    render();
  } catch {
    toast("state stale", true);
    if (state) render();
  }
}

async function refreshAfterControlFailure() {
  revertControls();
  try {
    await poll();
  } catch {
    /* poll toasts stale and re-renders last good state */
  }
}

async function setArmed(armed) {
  try {
    if (armed) {
      await api("/control/arm", { method: "POST" });
    } else {
      await api("/control/disarm", { method: "POST" });
    }
    await poll();
  } catch {
    await refreshAfterControlFailure();
  }
}

async function saveSize() {
  const size_eth = Number($("size-eth").value);
  if (!Number.isFinite(size_eth) || size_eth <= 0) {
    toast("size must be positive", true);
    revertControls();
    return;
  }
  try {
    await api("/control/size", {
      method: "PUT",
      body: JSON.stringify({ size_eth }),
    });
    await poll();
  } catch {
    await refreshAfterControlFailure();
  }
}

async function saveGas() {
  const gas_gwei = Number($("gas-gwei").value);
  if (!Number.isFinite(gas_gwei) || gas_gwei <= 0) {
    toast("gas must be positive", true);
    revertControls();
    return;
  }
  try {
    await api("/control/gas", {
      method: "PUT",
      body: JSON.stringify({ gas_gwei }),
    });
    await poll();
  } catch {
    await refreshAfterControlFailure();
  }
}

async function kill() {
  if (!window.confirm("Kill blocks new sends and flattens open positions?")) return;
  await api("/control/kill", { method: "POST" });
  await poll();
}

async function unkill() {
  await api("/control/unkill", { method: "POST" });
  await poll();
}

async function flatAll() {
  if (!window.confirm("Flatten every open position?")) return;
  await api("/control/flat", { method: "POST" });
  await poll();
}

async function flatPosition(id) {
  await api(`/positions/${id}/flat`, { method: "POST" });
  await poll();
}

async function toggleWallet(addr, enabled) {
  await api(`/wallets/${addr}`, {
    method: "PUT",
    body: JSON.stringify({ enabled }),
  });
  await poll();
}

async function sweepWallet(from, to, amountEth) {
  if (!amountEth || amountEth <= 0 || !Number.isFinite(amountEth)) {
    toast("Enter a positive ETH amount", true);
    return;
  }
  try {
    const result = await api("/wallet/sweep", {
      method: "POST",
      body: JSON.stringify({ from, to, amount_eth: amountEth }),
    });
    toast(`Sweep ok · ${shortAddr(result.tx_hash)}`);
  } catch (error) {
    /* api() already toasted 401/409 */
  }
}

function wireControls() {
  $("armed").addEventListener("change", () => {
    setArmed($("armed").checked).catch(() => {});
  });

  $("size-eth").addEventListener("change", () => {
    saveSize().catch(() => {});
  });

  $("gas-gwei").addEventListener("change", () => {
    saveGas().catch(() => {});
  });

  $("kill").addEventListener("click", () => {
    kill().catch(() => {});
  });

  $("unkill").addEventListener("click", () => {
    unkill().catch(() => {});
  });

  $("flat-all").addEventListener("click", () => {
    flatAll().catch(() => {});
  });

  const explorerSelect = $("explorer-select");
  const savedExplorer = localStorage.getItem(EXPLORER_KEY);
  if (savedExplorer) explorerSelect.value = savedExplorer;
  explorerSelect.addEventListener("change", () => {
    localStorage.setItem(EXPLORER_KEY, explorerSelect.value);
    if (state) render();
  });

  const tokenInput = $("admin-token");
  const savedToken = localStorage.getItem(TOKEN_KEY);
  if (savedToken) tokenInput.value = savedToken;
  tokenInput.addEventListener("change", () => {
    localStorage.setItem(TOKEN_KEY, tokenInput.value);
  });

  $("live-tab-curve").addEventListener("click", () => setLiveTab("curve"));
  $("live-tab-grads").addEventListener("click", () => setLiveTab("grads"));
}

wireControls();
poll();
setInterval(poll, 2000);
