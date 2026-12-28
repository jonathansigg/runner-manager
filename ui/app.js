"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

// ------------------------------------------------------------------ state

const S = {
  info: null,
  gh: null,
  local: [],
  remote: [],
  localLoaded: false,
  remoteLoaded: false,
  page: "runners",
  detail: null, // folder
  tab: "overview",
  busy: {}, // folder -> label of a running quick action
  logs: { folder: null, files: [], file: null, live: true, filter: "", wrap: true, text: "", timer: null, size: 0 },
  vars: { scope: null, data: null, loading: false },
  suggest: null,
  fold: JSON.parse(localStorage.getItem("rm.fold") || '{"g":{},"r":{}}'), // collapsed repo groups / runners
  listFilter: "", // "" = all repos/orgs, else scope path
  packages: null,
};

const main = document.getElementById("main");

// ------------------------------------------------------------------ helpers

const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const scopeKey = (s) => (s ? `${s.kind}:${s.path.toLowerCase()}` : "");
const sameScope = (a, b) => a && b && scopeKey(a) === scopeKey(b);
/** t() with every parameter HTML-escaped: for texts that go into innerHTML. */
const th = (key, params) => t(key, params && Object.fromEntries(Object.entries(params).map(([k, v]) => [k, esc(v)])));

function fmtBytes(n) {
  if (n < 1024) return `${n} B`;
  if (n < 1048576) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1048576).toFixed(1)} MB`;
}
function fmtTime(unix) {
  if (!unix) return "";
  return new Date(unix * 1000).toLocaleString(locale(), { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit" });
}
function fmtIso(iso) {
  if (!iso) return "";
  return new Date(iso).toLocaleString(locale(), { day: "2-digit", month: "2-digit", year: "numeric", hour: "2-digit", minute: "2-digit" });
}

const I = {
  play: '<svg viewBox="0 0 16 16" fill="currentColor"><path d="M4.5 2.8v10.4c0 .5.6.8 1 .5l8-5.2a.6.6 0 0 0 0-1l-8-5.2c-.4-.3-1 0-1 .5z"/></svg>',
  stop: '<svg viewBox="0 0 16 16" fill="currentColor"><rect x="3.5" y="3.5" width="9" height="9" rx="1.5"/></svg>',
  restart: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"><path d="M13 8a5 5 0 1 1-1.6-3.7M13 2.5v3h-3"/></svg>',
  logs: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"><path d="M3 3.5h10M3 6.5h10M3 9.5h7M3 12.5h5"/></svg>',
  edit: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round"><path d="M10.5 2.5l3 3L6 13H3v-3z"/></svg>',
  more: '<svg viewBox="0 0 16 16" fill="currentColor"><circle cx="3.5" cy="8" r="1.4"/><circle cx="8" cy="8" r="1.4"/><circle cx="12.5" cy="8" r="1.4"/></svg>',
  plus: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M8 3v10M3 8h10"/></svg>',
  refresh: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"><path d="M13.5 8a5.5 5.5 0 0 1-9.9 3.3M2.5 8a5.5 5.5 0 0 1 9.9-3.3M12.5 1.8v3h-3M3.5 14.2v-3h3"/></svg>',
  folder: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round"><path d="M2 4.5c0-.6.4-1 1-1h3.2l1.5 1.5H13c.6 0 1 .4 1 1v6.5c0 .6-.4 1-1 1H3c-.6 0-1-.4-1-1z"/></svg>',
  repo: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round"><path d="M3.5 13.5V3a1 1 0 0 1 1-1H13v9.5H4.5a1 1 0 0 0-1 1 1 1 0 0 0 1 1H13"/></svg>',
  org: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5"><circle cx="5.5" cy="6" r="2.2"/><circle cx="11" cy="6.5" r="1.8"/><path d="M1.8 13.5c.4-2.2 1.9-3.4 3.7-3.4s3.3 1.2 3.7 3.4M9.6 10.4c1.8-.4 3.9.4 4.6 3.1"/></svg>',
  trash: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"><path d="M2.5 4.5h11M6 4.5V3h4v1.5M4 4.5l.7 9h6.6l.7-9"/></svg>',
  ext: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"><path d="M9 2.5h4.5V7M13.5 2.5 7.5 8.5M12 10v3.5H2.5V4H6"/></svg>',
  back: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M10 3 5 8l5 5"/></svg>',
  ver: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5"><path d="M2.5 8.5 8 3h5.5v5.5L8 14z"/><circle cx="10.7" cy="5.3" r="1"/></svg>',
  svc: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5"><circle cx="8" cy="8" r="2.2"/><path d="M8 1.8v2M8 12.2v2M1.8 8h2M12.2 8h2M3.6 3.6 5 5M11 11l1.4 1.4M3.6 12.4 5 11M11 5l1.4-1.4"/></svg>',
  user: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5"><circle cx="8" cy="5.5" r="2.7"/><path d="M2.8 14c.6-2.8 2.7-4.2 5.2-4.2s4.6 1.4 5.2 4.2"/></svg>',
  hand: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"><path d="M5.5 8V3.5a1 1 0 0 1 2 0V7m0-1.5V2.8a1 1 0 0 1 2 0V7m0-3.2a1 1 0 0 1 2 0V9c0 2.8-1.8 5-4.5 5-1.8 0-2.8-.8-3.8-2.3L2.5 9.3a1 1 0 0 1 1.6-1.2L5.5 9.5"/></svg>',
  env: '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"><path d="M2.5 4h4M9.5 4h4M2.5 8h7M12.5 8h1M2.5 12h2M7.5 12h6"/></svg>',
};

function toast(msg, kind = "ok", ms) {
  const box = document.getElementById("toasts");
  const el = document.createElement("div");
  el.className = `toast ${kind}`;
  el.innerHTML = `<span class="dot ${kind === "err" ? "err" : kind === "ok" ? "ok" : "warn"}" style="margin-top:4px"></span><span>${esc(msg)}</span><button class="x" aria-label="${esc(t("common.close"))}">×</button>`;
  el.querySelector(".x").onclick = () => el.remove();
  box.appendChild(el);
  setTimeout(() => el.remove(), ms ?? (kind === "err" ? 12000 : 4500));
}

async function call(cmd, args, { quiet } = {}) {
  try {
    return await invoke(cmd, args);
  } catch (e) {
    if (!quiet) toast(String(e), "err");
    throw e;
  }
}

// ------------------------------------------------------------------ modals

function modal({ title, body, foot = "", wide = false, onClose }) {
  const back = document.createElement("div");
  back.className = "modal-back";
  back.innerHTML = `<div class="modal ${wide ? "wide" : ""}" role="dialog" aria-modal="true">
    <div class="modal-head"><h2>${title}</h2><span class="spacer"></span><button class="btn ghost sm icon" data-close aria-label="${esc(t("common.close"))}">×</button></div>
    <div class="modal-body">${body}</div>
    ${foot ? `<div class="modal-foot">${foot}</div>` : ""}
  </div>`;
  let closed = false;
  const close = () => {
    if (closed) return;
    closed = true;
    back.remove();
    document.removeEventListener("keydown", onKey);
    onClose && onClose();
  };
  const onKey = (e) => {
    if (e.key === "Escape" && !back.dataset.locked) close();
  };
  back.addEventListener("click", (e) => {
    if (e.target.closest("[data-close]") && !back.dataset.locked) close();
  });
  document.addEventListener("keydown", onKey);
  document.body.appendChild(back);
  const first = back.querySelector("input:not([type=hidden]):not([type=radio]):not([type=checkbox]), select, textarea");
  if (first) setTimeout(() => first.focus(), 30);
  return { el: back, close, $: (sel) => back.querySelector(sel), $$: (sel) => [...back.querySelectorAll(sel)] };
}

function confirmBox(title, html, okLabel, danger = false) {
  return new Promise((resolve) => {
    let result = false;
    const m = modal({
      title,
      body: `<div style="line-height:1.55">${html}</div>`,
      foot: `<button class="btn" data-close>${t("common.cancel")}</button><button class="btn ${danger ? "danger" : "primary"}" data-ok>${esc(okLabel || t("common.ok"))}</button>`,
      onClose: () => resolve(result),
    });
    m.$("[data-ok]").onclick = () => {
      result = true;
      m.close();
    };
    setTimeout(() => m.$("[data-ok]").focus(), 30);
  });
}

// Long job with streamed output (create, edit, delete, download).
const opListeners = {};
listen("op", (e) => {
  const h = opListeners[e.payload.op];
  if (h) h(e.payload.line);
});

async function runOp(title, fn) {
  const id = `op${Date.now()}${Math.random().toString(36).slice(2, 6)}`;
  const m = modal({
    title: esc(title),
    wide: true,
    body: `<div class="op-state"><span class="spinner"></span><span data-state>${t("op.running")}</span></div><div class="op-log" data-log></div>`,
    foot: `<button class="btn" data-close disabled>${t("common.close")}</button>`,
  });
  m.el.dataset.locked = "1";
  const log = m.$("[data-log]");
  const add = (line, color) => {
    const d = document.createElement("div");
    if (color) d.style.color = color;
    d.textContent = line;
    log.appendChild(d);
    log.scrollTop = log.scrollHeight;
  };
  opListeners[id] = (l) => add(l);
  let ok = false;
  let res;
  try {
    res = await fn(id);
    ok = true;
    const msg = typeof res === "string" ? res : t("op.done");
    m.$("[data-state]").textContent = msg;
    m.$(".spinner").outerHTML = '<span class="dot ok"></span>';
    add("✓ " + msg, "var(--ok)");
  } catch (e) {
    m.$("[data-state]").textContent = t("op.failed");
    m.$(".spinner").outerHTML = '<span class="dot err"></span>';
    add("✗ " + String(e), "var(--err)");
  }
  delete opListeners[id];
  delete m.el.dataset.locked;
  const btn = m.$("[data-close]");
  btn.disabled = false;
  btn.classList.add("primary");
  btn.focus();
  refreshAll();
  return ok ? res : null;
}

let menuEl = null;
function openMenu(anchor, items) {
  closeMenu();
  menuEl = document.createElement("div");
  menuEl.className = "menu";
  menuEl.innerHTML = items
    .map((it, i) => (it === "-" ? "<hr>" : `<button data-i="${i}" class="${it.danger ? "danger" : ""}">${it.icon || ""}<span>${esc(it.label)}</span></button>`))
    .join("");
  document.body.appendChild(menuEl);
  const r = anchor.getBoundingClientRect();
  const mw = menuEl.offsetWidth, mh = menuEl.offsetHeight;
  menuEl.style.left = Math.max(8, Math.min(r.right - mw, window.innerWidth - mw - 8)) + "px";
  menuEl.style.top = (r.bottom + 4 + mh > window.innerHeight ? r.top - mh - 4 : r.bottom + 4) + "px";
  menuEl.addEventListener("click", (e) => {
    const b = e.target.closest("button[data-i]");
    if (!b) return;
    const it = items[+b.dataset.i];
    closeMenu();
    it.run();
  });
  setTimeout(() => document.addEventListener("click", closeMenu, { once: true }), 0);
}
function closeMenu() {
  if (menuEl) menuEl.remove();
  menuEl = null;
}

// ------------------------------------------------------------------ data

let localLoading = false, remoteLoading = false;

async function refreshLocal() {
  if (localLoading) return;
  localLoading = true;
  try {
    S.local = await invoke("list_local");
    S.localLoaded = true;
  } catch (e) {
    console.error(e);
  } finally {
    localLoading = false;
  }
  document.getElementById("nav-count").textContent = S.local.length;
  softRender();
}

async function refreshRemote() {
  if (remoteLoading) return;
  remoteLoading = true;
  try {
    const scopes = [];
    for (const l of S.local) if (l.scope && !scopes.some((s) => sameScope(s, l.scope))) scopes.push(l.scope);
    S.remote = await invoke("list_remote", { scopes });
    S.remoteLoaded = true;
  } catch (e) {
    console.error(e);
  } finally {
    remoteLoading = false;
  }
  softRender();
}

async function refreshAll() {
  await refreshLocal();
  await refreshRemote();
}

function knownScopes() {
  const out = [];
  const add = (s) => s && s.path && !out.some((x) => sameScope(x, s)) && out.push(s);
  S.local.forEach((l) => add(l.scope));
  (S.info?.config.scopes || []).forEach(add);
  S.remote.forEach((r) => add(r.scope));
  return out;
}

/** GitHub's record for a local runner: undefined = not loaded (yet), null = not on GitHub. */
function remoteFor(l) {
  if (!l.scope) return undefined;
  const sr = S.remote.find((x) => sameScope(x.scope, l.scope));
  if (!sr || sr.error) return undefined;
  return sr.runners.find((r) => r.id === l.agent_id) || sr.runners.find((r) => r.name === l.name) || null;
}

function remoteOnly() {
  const out = [];
  for (const sr of S.remote) {
    for (const r of sr.runners) {
      const local = S.local.find((l) => sameScope(l.scope, sr.scope) && (l.agent_id === r.id || l.name === r.name));
      if (!local) out.push({ scope: sr.scope, r });
    }
  }
  return out;
}

function statusOf(l, r) {
  if (S.busy[l.folder]) return { cls: "busy", text: S.busy[l.folder], dot: "busy" };
  if (!l.configured) return { cls: "warn", text: t("st.unregistered"), dot: "warn" };
  if (r === null) return { cls: "err", text: t("st.not_on_github"), dot: "err" };
  if (l.running) {
    if (r?.busy) return { cls: "busy", text: t("st.busy"), dot: "busy" };
    if (r?.status === "online") return { cls: "ok", text: t("st.online_ready"), dot: "ok" };
    if (r?.status === "offline") return { cls: "warn", text: t("st.connecting"), dot: "warn" };
    return { cls: "ok", text: t("st.running"), dot: "ok" };
  }
  if (r?.status === "online") return { cls: "ok", text: t("st.online"), dot: "ok" };
  return { cls: "", text: t("st.stopped"), dot: "" };
}

const MODE_ICONS = { manual: I.hand, logon: I.user, service: I.svc };
const modeLabel = (m) => t(`mode.${MODE_ICONS[m] ? m : "manual"}`);
const modeDesc = (m) => t(`mode.${MODE_ICONS[m] ? m : "manual"}_desc`);
const modeIcon = (m) => MODE_ICONS[m] || I.hand;

function labelChips(r, max = 99) {
  if (r === undefined) return `<span class="muted small">${t("labels.loading")}</span>`;
  if (r === null) return '<span class="muted small">—</span>';
  const ls = r.labels.slice().sort((a, b) => a.custom - b.custom);
  const shown = ls.slice(0, max);
  return `<div class="chips">${shown.map((l) => `<span class="chip ${l.custom ? "custom" : ""}" title="${esc(t(l.custom ? "labels.custom" : "labels.default"))}">${esc(l.name)}</span>`).join("")}${ls.length > max ? `<span class="chip">+${ls.length - max}</span>` : ""}</div>`;
}

function scopeLink(s) {
  if (!s) return '<span class="muted">—</span>';
  return `<span class="scope-link">${(s.kind === "org" ? I.org : I.repo).replace("<svg", '<svg class="scope-ico"')}<a data-act="url" data-url="https://github.com/${esc(s.path)}">${esc(s.path)}</a></span>`;
}

function githubRunnerUrl(l) {
  if (!l.scope || !l.agent_id) return "";
  return `https://github.com/${l.scope.kind === "org" ? `organizations/${l.scope.path}` : l.scope.path}/settings/actions/runners/${l.agent_id}`;
}

// ------------------------------------------------------------------ rendering

function render() {
  document.querySelectorAll(".nav-item").forEach((b) => b.classList.toggle("active", b.dataset.page === S.page));
  if (S.page !== "runners" || !S.detail) stopLogPolling();
  if (S.page === "runners") S.detail ? renderDetail() : renderList();
  else if (S.page === "vars") renderVars();
  else if (S.page === "settings") renderSettings();
}

/** A refresh: redraw only what holds no user input. */
function softRender() {
  if (S.page !== "runners") return;
  if (!S.detail) return renderList();
  const l = S.local.find((x) => x.folder === S.detail);
  if (!l) {
    S.detail = null;
    return renderList();
  }
  const head = document.getElementById("detail-head");
  if (head) head.innerHTML = detailHead(l, remoteFor(l));
  if (S.tab === "overview") {
    const b = document.getElementById("tab-body");
    if (b) b.innerHTML = overviewTab(l, remoteFor(l));
  }
}

function startStopBtn(l, small) {
  const cls = small ? "btn sm" : "btn";
  if (!l.configured) return `<button class="${cls} primary" data-act="register" data-folder="${esc(l.folder)}">${I.plus}${t("act.register")}</button>`;
  if (S.busy[l.folder]) return `<button class="${cls}" disabled><span class="spinner sm"></span>${esc(S.busy[l.folder])}</button>`;
  return l.running
    ? `<button class="${cls} danger" data-act="stop" data-folder="${esc(l.folder)}">${I.stop}${t("act.stop")}</button>`
    : `<button class="${cls} ok" data-act="start" data-folder="${esc(l.folder)}">${I.play}${t("act.start")}</button>`;
}

function renderList() {
  const cfg = S.info?.config;
  const ghBanner =
    S.gh && !S.gh.signed_in
      ? `<div class="banner err"><span class="dot err"></span><span>${S.gh.installed ? t("gh.not_signed_in_html") : t("gh.missing_html")}</span><button class="btn sm" data-act="recheck-gh">${t("act.recheck")}</button></div>`
      : "";
  const errs = S.remote.filter((r) => r.error).map((r) => `<div class="banner warn"><span class="dot warn"></span><span><b>${esc(r.scope.path)}</b>: ${esc(r.error)}</span></div>`).join("");

  let cards;
  if (!S.localLoaded) cards = `<div class="card empty"><span class="spinner" style="margin:0 auto 10px;display:block"></span>${t("list.loading")}</div>`;
  else if (!S.local.length)
    cards = `<div class="card empty"><div class="big">${th("list.empty_title", { root: cfg?.root })}</div><div>${t("list.empty_text")}</div><div style="margin-top:16px"><button class="btn primary" data-act="create">${I.plus}${t("act.new_runner")}</button></div></div>`;
  else cards = groupedCards();

  const ro = remoteOnly();
  const roHtml = ro.length
    ? `<div class="card"><div class="card-head"><h2>${t("remote.title")}</h2><span class="muted small">${t("remote.sub")}</span></div>
      <table class="table"><thead><tr><th>${t("col.name")}</th><th>${t("col.status")}</th><th>${t("col.scope")}</th><th>${t("col.labels")}</th><th></th></tr></thead><tbody>
      ${ro
        .map(
          ({ scope, r }) => `<tr><td><b>${esc(r.name)}</b><div class="muted small">ID ${r.id} · ${esc(r.os)}</div></td>
        <td><span class="pill ${r.busy ? "busy" : r.status === "online" ? "ok" : ""}"><span class="dot ${r.busy ? "busy" : r.status === "online" ? "ok" : ""}"></span>${t(r.busy ? "st.busy_short" : r.status === "online" ? "st.online" : "st.offline")}</span></td>
        <td class="small">${scopeLink(scope)}</td><td>${labelChips(r, 5)}</td>
        <td class="act"><button class="btn sm" data-act="remote-labels" data-scope='${esc(JSON.stringify(scope))}' data-id="${r.id}">${I.edit}${t("col.labels")}</button>
        <button class="btn sm danger" data-act="remote-delete" data-scope='${esc(JSON.stringify(scope))}' data-id="${r.id}" data-name="${esc(r.name)}">${I.trash}${t("act.remove")}</button></td></tr>`
        )
        .join("")}
      </tbody></table></div>`
    : "";

  const running = S.local.filter((l) => l.running).length;
  main.innerHTML = `<div class="page">
    <div class="page-head">
      <div><h1>${t("nav.runners")}</h1><div class="sub">${th("list.sub", { root: cfg?.root || "", count: S.local.length, running })}</div></div>
      <div class="actions">
        <button class="btn" data-act="refresh">${I.refresh}${t("act.refresh")}</button>
        <button class="btn primary" data-act="create">${I.plus}${t("act.new_runner")}</button>
      </div>
    </div>
    ${ghBanner}${errs}
    ${cards}
    ${roHtml}
  </div>`;
}

function toggleFold(kind, key) {
  if (S.fold[kind][key]) delete S.fold[kind][key];
  else S.fold[kind][key] = 1;
  localStorage.setItem("rm.fold", JSON.stringify(S.fold));
  renderList();
}

function groupedCards() {
  const groups = new Map();
  for (const l of S.local) {
    const key = l.scope?.path || "";
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(l);
  }
  const keys = [...groups.keys()].sort((a, b) => a.localeCompare(b));
  if (S.listFilter && !groups.has(S.listFilter)) S.listFilter = "";
  const shown = S.listFilter ? [S.listFilter] : keys;
  const filter = keys.length > 1
    ? `<div class="list-filter"><label for="list-filter">${t("list.filter")}</label><select id="list-filter"><option value="">${t("list.all")} (${S.local.length})</option>${keys
        .map((k) => `<option value="${esc(k)}" ${k === S.listFilter ? "selected" : ""}>${esc(k || t("list.no_scope"))} (${groups.get(k).length})</option>`)
        .join("")}</select></div>`
    : "";
  return (
    filter +
    shown
      .map(
        (k) => {
          const closed = !!S.fold.g[k];
          return `<section class="group ${closed ? "closed" : ""}"><h3 class="group-head" data-act="fold-group" data-key="${esc(k)}" role="button" tabindex="0" aria-expanded="${!closed}"><span class="chev">▾</span>${esc(k || t("list.no_scope"))}<span class="muted small">${groups.get(k).length}</span></h3>${closed ? "" : `<div class="runner-grid">${groups.get(k).map(runnerCard).join("")}</div>`}</section>`;
        }
      )
      .join("")
  );
}

function runnerCard(l) {
  const r = remoteFor(l);
  const st = statusOf(l, r);
  const closed = !!S.fold.r[l.folder];
  return `<div class="card runner-card ${r?.busy ? "busy" : ""} ${closed ? "closed" : ""}" data-act="open" data-folder="${esc(l.folder)}">
    <div class="top">
      <button class="btn sm icon ghost chev" data-act="fold-runner" data-folder="${esc(l.folder)}" aria-expanded="${!closed}" aria-label="${esc(t("list.fold"))}">▾</button>
      <span class="dot ${st.dot}"></span>
      <span class="name" title="${esc(l.name || l.folder)}">${esc(l.name || l.folder)}</span>
      <div class="pills">
        <span class="pill ${st.cls}">${esc(st.text)}</span>
        <span class="pill" title="${esc(modeDesc(l.mode))}">${modeIcon(l.mode)}${modeLabel(l.mode)}</span>
      </div>
    </div>
    ${closed ? "" : `<div class="meta">
      ${scopeLink(l.scope)}
      <span>${I.folder}${esc(l.folder)}</span>
      ${l.version ? `<span>${I.ver}v${esc(l.version)}</span>` : ""}
      ${r?.group ? `<span>${I.org}${esc(r.group)}</span>` : ""}
    </div>
    ${labelChips(r)}`}
    ${closed ? "" : `<div class="bar">
      ${startStopBtn(l, true)}
      <button class="btn sm" data-act="logs" data-folder="${esc(l.folder)}">${I.logs}${t("tab.logs")}</button>
      <button class="btn sm" data-act="edit" data-folder="${esc(l.folder)}">${I.edit}${t("tab.edit")}</button>
      <span class="spacer"></span>
      <button class="btn sm icon ghost" data-act="menu" data-folder="${esc(l.folder)}" aria-label="${esc(t("act.more"))}">${I.more}</button>
    </div>`}
  </div>`;
}

function detailHead(l, r) {
  const st = statusOf(l, r);
  return `<button class="btn ghost icon" data-act="back" aria-label="${esc(t("act.back"))}">${I.back}</button>
    <span class="dot ${st.dot}"></span>
    <h1>${esc(l.name || l.folder)}</h1>
    <span class="pill ${st.cls}">${esc(st.text)}</span>
    <span class="pill">${modeIcon(l.mode)}${modeLabel(l.mode)}</span>
    <div class="actions">
      ${startStopBtn(l)}
      ${l.configured && l.running && !S.busy[l.folder] ? `<button class="btn" data-act="restart" data-folder="${esc(l.folder)}">${I.restart}${t("act.restart")}</button>` : ""}
      <button class="btn icon" data-act="menu" data-folder="${esc(l.folder)}" aria-label="${esc(t("act.more"))}">${I.more}</button>
    </div>`;
}

function renderDetail() {
  const l = S.local.find((x) => x.folder === S.detail);
  if (!l) {
    S.detail = null;
    return renderList();
  }
  const r = remoteFor(l);
  const tabs = ["overview", "logs", "edit", "env"];
  main.innerHTML = `<div class="page">
    <div class="detail-head" id="detail-head">${detailHead(l, r)}</div>
    <div class="tabs">${tabs.map((k) => `<button class="tab ${S.tab === k ? "active" : ""}" data-act="tab" data-tab="${k}">${t(`tab.${k}`)}</button>`).join("")}</div>
    <div id="tab-body"></div>
  </div>`;
  const body = document.getElementById("tab-body");
  if (S.tab !== "logs") stopLogPolling();
  if (S.tab === "overview") body.innerHTML = overviewTab(l, r);
  else if (S.tab === "logs") mountLogs(body, l);
  else if (S.tab === "edit") mountSettings(body, l, r);
  else if (S.tab === "env") mountEnv(body, l);
}

function overviewTab(l, r) {
  const ghUrl = githubRunnerUrl(l);
  const svc = l.service;
  const task = l.task;
  const ghState =
    r === undefined
      ? `<span class="muted">${t("ov.loading")}</span>`
      : r === null
        ? `<span style="color:var(--err)">${t("ov.not_found")}</span>`
        : `${t(r.status === "online" ? "st.online" : "st.offline")}${r.busy ? " · " + t("st.busy") : ""}`;
  return `<div class="two" style="margin-top:14px">
    <div class="card">
      <div class="card-head"><h2>${t("ov.runner")}</h2>${ghUrl ? `<div class="actions"><button class="btn sm" data-act="url" data-url="${esc(ghUrl)}">${I.ext}${t("act.on_github")}</button></div>` : ""}</div>
      <dl class="kv">
        <dt>${t("col.name")}</dt><dd>${esc(l.name || "—")}</dd>
        <dt>${t("ov.id")}</dt><dd>${l.agent_id || "—"}</dd>
        <dt>${t(l.scope?.kind === "org" ? "scope.org" : "scope.repo")}</dt><dd>${scopeLink(l.scope)}</dd>
        <dt>${t("ov.gh_status")}</dt><dd>${ghState}</dd>
        ${r?.group ? `<dt>${t("ov.group")}</dt><dd>${esc(r.group)}</dd>` : ""}
        <dt>${t("col.labels")}</dt><dd>${labelChips(r)}</dd>
        <dt>${t("ov.version")}</dt><dd>${esc(l.version || "—")}${l.disable_update ? ` <span class="muted small">(${t("ov.no_update")})</span>` : ""}</dd>
        ${l.ephemeral ? `<dt>${t("ov.ephemeral")}</dt><dd>${t("ov.ephemeral_yes")}</dd>` : ""}
      </dl>
    </div>
    <div class="card">
      <div class="card-head"><h2>${t("ov.this_pc")}</h2><div class="actions"><button class="btn sm" data-act="folder" data-folder="${esc(l.folder)}">${I.folder}${t("act.open_folder")}</button></div></div>
      <dl class="kv">
        <dt>${t("ov.folder")}</dt><dd class="mono">${esc(l.dir)}</dd>
        <dt>${t("ov.work")}</dt><dd class="mono">${esc(l.work || "_work")}</dd>
        <dt>${t("ov.start_mode")}</dt><dd>${modeLabel(l.mode)}</dd>
        ${svc ? `<dt>${t("ov.service")}</dt><dd class="mono">${esc(svc.name)}</dd><dt>${t("ov.service_state")}</dt><dd>${esc(svc.state)} · ${t("ov.start")}: ${esc(svc.start)}${svc.delayed ? ` (${t("ov.delayed")})` : ""}</dd><dt>${t("ov.account")}</dt><dd>${esc(svc.account)}</dd>` : ""}
        ${task ? `<dt>${t("ov.task")}</dt><dd>${esc(task.name)}</dd><dt>${t("ov.task_state")}</dt><dd>${esc(task.state)}${task.ours ? "" : ` <span class="muted small">(${t("ov.old_task")})</span>`}</dd>` : ""}
        <dt>${t("ov.processes")}</dt><dd>${l.processes.length ? l.processes.map((p) => `<div class="mono">${esc(p.name)} <span class="muted">PID ${p.pid}</span></div>`).join("") : l.mode === "service" && l.running ? `<span class="muted">${t("ov.in_service")}</span>` : `<span class="muted">${t("ov.none")}</span>`}</dd>
      </dl>
    </div>
  </div>`;
}

// ------------------------------------------------------------------ logs

function stopLogPolling() {
  if (S.logs.timer) clearInterval(S.logs.timer);
  S.logs.timer = null;
}

async function mountLogs(body, l) {
  const L = S.logs;
  if (L.folder !== l.folder) Object.assign(L, { folder: l.folder, files: [], file: null, text: "", size: 0 });
  body.innerHTML = `<div class="logs" style="margin-top:14px">
    <div class="card log-files" id="log-files"><div class="muted small" style="padding:10px">${t("logs.loading")}</div></div>
    <div class="card log-view">
      <div class="log-tools">
        <span class="mono small" id="log-name" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap;max-width:320px"></span>
        <span class="muted small" id="log-size"></span>
        <span class="spacer"></span>
        <input type="text" id="log-filter" placeholder="${esc(t("logs.filter"))}" value="${esc(L.filter)}">
        <label class="check small"><input type="checkbox" id="log-live" ${L.live ? "checked" : ""}>${t("logs.live")}</label>
        <label class="check small"><input type="checkbox" id="log-wrap" ${L.wrap ? "checked" : ""}>${t("logs.wrap")}</label>
        <button class="btn sm" id="log-bottom" title="${esc(t("logs.bottom"))}">↓</button>
      </div>
      <pre class="log-pre" id="log-pre"></pre>
    </div>
  </div>`;
  document.getElementById("log-filter").oninput = (e) => {
    L.filter = e.target.value;
    paintLog(true);
  };
  document.getElementById("log-live").onchange = (e) => (L.live = e.target.checked);
  document.getElementById("log-wrap").onchange = (e) => {
    L.wrap = e.target.checked;
    paintLog(false);
  };
  document.getElementById("log-bottom").onclick = () => {
    const p = document.getElementById("log-pre");
    p.scrollTop = p.scrollHeight;
  };
  document.getElementById("log-files").addEventListener("click", (e) => {
    const f = e.target.closest("[data-file]");
    if (!f) return;
    L.file = f.dataset.file;
    L.text = "";
    paintFiles();
    loadLog(true);
  });
  await loadFiles();
  await loadLog(true);
  stopLogPolling();
  let tick = 0;
  L.timer = setInterval(async () => {
    if (!L.live || S.tab !== "logs") return;
    tick++;
    if (tick % 4 === 0) await loadFiles();
    await loadLog(false);
  }, 1500);
}

async function loadFiles() {
  const L = S.logs;
  try {
    L.files = await invoke("logs_list", { folder: L.folder });
  } catch {
    L.files = [];
  }
  if (!L.file || !L.files.some((f) => f.file === L.file)) {
    const pick = L.files.find((f) => f.kind === "console") || L.files.find((f) => f.kind === "runner") || L.files[0];
    L.file = pick ? pick.file : null;
  }
  paintFiles();
}

function paintFiles() {
  const L = S.logs;
  const box = document.getElementById("log-files");
  if (!box) return;
  if (!L.files.length) {
    box.innerHTML = `<div class="muted small" style="padding:10px">${t("logs.none")}</div>`;
    return;
  }
  let html = "";
  for (const kind of ["job", "console", "runner", "worker", "other"]) {
    const fs = L.files.filter((f) => f.kind === kind);
    if (!fs.length) continue;
    html += `<div class="log-group">${t(`logs.kind_${kind}`)}</div>`;
    html += fs
      .slice(0, kind === "worker" || kind === "runner" ? 25 : 50)
      .map((f) => `<div class="log-file ${f.file === L.file ? "active" : ""}" data-file="${esc(f.file)}"><span class="n" title="${esc(f.file)}">${esc(f.file.replace(/^pages\//, ""))}</span><span class="m"><span>${fmtTime(f.modified)}</span><span>${fmtBytes(f.size)}</span></span></div>`)
      .join("");
  }
  box.innerHTML = html;
}

async function loadLog(jump) {
  const L = S.logs;
  const pre = document.getElementById("log-pre");
  if (!pre) return;
  document.getElementById("log-name").textContent = L.file || "";
  if (!L.file) {
    pre.textContent = "";
    return;
  }
  try {
    const res = await invoke("logs_tail", { folder: L.folder, file: L.file, max: 768 * 1024 });
    if (res.text === L.text && !jump) return;
    L.text = res.text;
    L.size = res.size;
    document.getElementById("log-size").textContent = fmtBytes(res.size) + (res.truncated ? ` · ${t("logs.tail")}` : "");
    paintLog(jump);
  } catch (e) {
    pre.textContent = String(e);
  }
}

function paintLog(jump) {
  const L = S.logs;
  const pre = document.getElementById("log-pre");
  if (!pre) return;
  const atBottom = pre.scrollTop + pre.clientHeight >= pre.scrollHeight - 30;
  pre.style.whiteSpace = L.wrap ? "pre-wrap" : "pre";
  const f = L.filter.trim().toLowerCase();
  let lines = L.text.split(/\r?\n/);
  if (f) lines = lines.filter((x) => x.toLowerCase().includes(f));
  if (lines.length > 6000) lines = lines.slice(-6000);
  const re = f ? new RegExp(f.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "gi") : null;
  pre.innerHTML = lines
    .map((line) => {
      let cls = "";
      if (/\b(ERR|ERROR|FATAL)\b|##\[error\]|Exception|failed/i.test(line)) cls = "e";
      else if (/\bWARN(ING)?\b|##\[warning\]/i.test(line)) cls = "w";
      else if (/√|Succeeded|Listening for Jobs|Connected to GitHub/.test(line)) cls = "o";
      else if (/\bINFO\b|\bVERB\b/.test(line)) cls = "i";
      let h = esc(line);
      if (re) h = h.replace(re, (m) => `<mark>${m}</mark>`);
      return cls ? `<span class="${cls}">${h}</span>` : h;
    })
    .join("\n");
  if (jump || (atBottom && L.live)) pre.scrollTop = pre.scrollHeight;
}

// ------------------------------------------------------------------ edit tab

function chipEditor(container, initial, locked = []) {
  let items = [...initial];
  container.classList.add("chip-input");
  const paint = () => {
    container.innerHTML =
      locked.map((l) => `<span class="chip lock" title="${esc(t("labels.default_fixed"))}">${esc(l)}</span>`).join("") +
      items.map((l, i) => `<span class="chip custom">${esc(l)}<button type="button" data-rm="${i}" aria-label="${esc(t("labels.remove", { name: l }))}">×</button></span>`).join("") +
      `<input type="text" placeholder="${items.length ? "" : esc(t("labels.placeholder"))}" aria-label="${esc(t("labels.new"))}">`;
    const inp = container.querySelector("input");
    inp.onkeydown = (e) => {
      if ((e.key === "Enter" || e.key === "," || e.key === " ") && inp.value.trim()) {
        e.preventDefault();
        addVals(inp.value);
      } else if (e.key === "Backspace" && !inp.value && items.length) {
        items.pop();
        paint();
        container.querySelector("input").focus();
      }
    };
    inp.onblur = () => inp.value.trim() && addVals(inp.value, true);
  };
  const addVals = (v, noFocus) => {
    for (const x of v.split(/[,\s]+/).map((s) => s.trim()).filter(Boolean)) {
      if (!items.some((i) => i.toLowerCase() === x.toLowerCase()) && !locked.some((i) => i.toLowerCase() === x.toLowerCase())) items.push(x);
    }
    paint();
    if (!noFocus) container.querySelector("input").focus();
  };
  container.addEventListener("click", (e) => {
    const b = e.target.closest("[data-rm]");
    if (b) {
      items.splice(+b.dataset.rm, 1);
      paint();
    } else container.querySelector("input")?.focus();
  });
  paint();
  return {
    get: () => {
      const inp = container.querySelector("input");
      if (inp && inp.value.trim()) addVals(inp.value, true);
      return [...items];
    },
  };
}

function modeFields(prefix, mode, svc = {}) {
  return `<div class="seg" role="radiogroup">
      ${Object.keys(MODE_ICONS).map((k) => `<label><input type="radio" name="${prefix}-mode" value="${k}" ${mode === k ? "checked" : ""}><span class="t">${modeLabel(k)}</span><span class="d">${modeDesc(k)}</span></label>`).join("")}
    </div>
    <div class="form ${mode === "service" ? "" : "hidden"}" data-svc style="margin-top:12px;padding:14px;border:1px solid var(--line);border-radius:11px">
      <div class="row">
        <div class="field"><label>${t("svc.account")}</label>
          <select data-k="account">
            <option value="network" ${svc.account === "network" || !svc.account ? "selected" : ""}>${t("svc.network")}</option>
            <option value="system" ${svc.account === "system" ? "selected" : ""}>${t("svc.system")}</option>
            <option value="user" ${svc.account === "user" ? "selected" : ""}>${t("svc.user")}</option>
          </select>
        </div>
        <div class="field" style="justify-content:flex-end"><label class="check"><input type="checkbox" data-k="delayed" ${svc.delayed ? "checked" : ""}>${t("svc.delayed")}</label></div>
      </div>
      <div class="row ${svc.account === "user" ? "" : "hidden"}" data-user>
        <div class="field"><label>${t("svc.username")}</label><input type="text" data-k="user" value="${esc(svc.user || S.info?.user || "")}" placeholder="PC\\name / name@domain"></div>
        <div class="field"><label>${t("svc.password")}</label><input type="password" data-k="password" autocomplete="off"></div>
      </div>
      <div class="row ${svc.account === "user" ? "" : "hidden"}" data-user style="align-items:center;gap:12px">
        <button type="button" class="btn sm" data-logon style="flex:0 0 auto">${I.check || ""}${t("svc.test_logon")}</button>
        <span class="small" data-logon-out style="flex:1"></span>
      </div>
      <div class="hint small muted">${t("svc.hint")}</div>
    </div>`;
}

function wireModeFields(root, prefix) {
  const svcBox = root.querySelector("[data-svc]");
  root.querySelectorAll(`input[name=${prefix}-mode]`).forEach((r) => (r.onchange = () => svcBox.classList.toggle("hidden", r.value !== "service" || !r.checked)));
  const acc = svcBox.querySelector("[data-k=account]");
  acc.onchange = () => svcBox.querySelectorAll("[data-user]").forEach((x) => x.classList.toggle("hidden", acc.value !== "user"));
  const out = svcBox.querySelector("[data-logon-out]");
  const testBtn = svcBox.querySelector("[data-logon]");
  svcBox.querySelectorAll("[data-k=user],[data-k=password]").forEach((x) => (x.oninput = () => (out.textContent = "")));
  testBtn.onclick = async () => {
    testBtn.disabled = true;
    out.className = "small muted";
    out.textContent = t("svc.testing");
    try {
      out.textContent = await invoke("test_logon", { user: svcBox.querySelector("[data-k=user]").value, password: svcBox.querySelector("[data-k=password]").value });
      out.className = "small ok-text";
    } catch (e) {
      out.textContent = String(e);
      out.className = "small err-text";
    } finally {
      testBtn.disabled = false;
    }
  };
  return () => ({
    mode: root.querySelector(`input[name=${prefix}-mode]:checked`)?.value || "manual",
    service: {
      account: acc.value,
      user: svcBox.querySelector("[data-k=user]").value,
      password: svcBox.querySelector("[data-k=password]").value,
      delayed: svcBox.querySelector("[data-k=delayed]").checked,
    },
  });
}

function svcAccountKind(a) {
  if (!a) return "";
  if (a === "LocalSystem") return "system";
  if (/networkservice|network service/i.test(a)) return "network";
  return "user";
}

async function mountSettings(body, l, r) {
  if (!l.configured) {
    body.innerHTML = `<div class="card" style="margin-top:14px"><div class="empty"><div class="big">${t("edit.unregistered")}</div><button class="btn primary" data-act="register" data-folder="${esc(l.folder)}">${I.plus}${t("act.register_now")}</button></div></div>`;
    return;
  }
  const custom = r ? r.labels.filter((x) => x.custom).map((x) => x.name) : [];
  const defaults = r ? r.labels.filter((x) => !x.custom).map((x) => x.name) : [];
  const svcKind = svcAccountKind(l.service?.account);
  body.innerHTML = `<div class="form" style="margin-top:14px">
    <div class="card">
      <div class="card-head"><h2>${t("col.labels")}</h2><span class="muted small">${t("edit.labels_sub")}</span><div class="actions"><button class="btn primary sm" id="save-labels" ${r ? "" : "disabled"}>${t("edit.save_labels")}</button></div></div>
      <div id="labels-ed"></div>
      ${r ? "" : `<div class="hint small muted" style="margin-top:8px">${t(r === null ? "edit.labels_not_registered" : "edit.labels_waiting")}</div>`}
    </div>

    <div class="card">
      <div class="card-head"><h2>${t("edit.reg_title")}</h2><span class="muted small">${t("edit.reg_sub")}</span></div>
      <div class="form">
        <div class="row">
          <div class="field"><label>${t("col.name")}</label><input type="text" id="ed-name" value="${esc(l.name)}" maxlength="64"></div>
          <div class="field"><label>${t("ov.work")}</label><input type="text" id="ed-work" value="${esc(l.work || "_work")}"><span class="hint">${t("edit.work_hint")}</span></div>
        </div>
        <div class="row">
          <label class="check"><input type="checkbox" id="ed-noupd" ${l.disable_update ? "checked" : ""}><span>${t("opt.no_update")}<span class="hint">${t("opt.no_update_hint")}</span></span></label>
          <label class="check"><input type="checkbox" id="ed-eph" ${l.ephemeral ? "checked" : ""}><span>${t("opt.ephemeral")}<span class="hint">${t("opt.ephemeral_hint")}</span></span></label>
        </div>
        ${l.service && svcKind === "user" ? `<div class="field"><label>${th("edit.svc_password", { account: l.service.account })}</label><input type="password" id="ed-svcpw" autocomplete="off"><span class="hint">${t("edit.svc_password_hint")}</span></div>` : ""}
        <div><button class="btn primary" id="save-reg">${t("edit.reregister")}</button></div>
      </div>
    </div>

    ${l.scope?.kind === "org" ? `<div class="card"><div class="card-head"><h2>${t("ov.group")}</h2><div class="actions"><button class="btn primary sm" id="save-group" disabled>${t("edit.move")}</button></div></div><select id="ed-group"><option>${t("edit.groups_loading")}</option></select></div>` : ""}

    <div class="card">
      <div class="card-head"><h2>${t("ov.start_mode")}</h2><span class="muted small">${th("edit.mode_current", { mode: modeLabel(l.mode) })}</span></div>
      <div id="mode-box">${modeFields("ed", l.mode, { account: svcKind || "network", user: svcKind === "user" ? l.service.account : "", delayed: l.service?.delayed })}</div>
      <div class="row" style="margin-top:14px;align-items:center">
        <label class="check" style="flex:0 0 auto"><input type="checkbox" id="mode-start" ${l.running ? "checked" : ""}>${t("edit.start_after")}</label>
        <span class="spacer"></span>
        <button class="btn primary" id="save-mode" style="flex:0 0 auto">${t("edit.apply_mode")}</button>
      </div>
    </div>

    <div class="card" style="border-color:rgba(255,84,112,.25)">
      <div class="card-head"><h2>${t("edit.delete_title")}</h2><span class="muted small">${t("edit.delete_sub")}</span><div class="actions"><button class="btn danger" data-act="delete" data-folder="${esc(l.folder)}">${I.trash}${t("act.delete_dots")}</button></div></div>
    </div>
  </div>`;

  const ed = chipEditor(document.getElementById("labels-ed"), custom, defaults);
  document.getElementById("save-labels").onclick = async (e) => {
    e.target.disabled = true;
    try {
      await call("set_labels", { scope: l.scope, id: r.id, labels: ed.get() });
      toast(t("toast.labels_saved"));
      await refreshRemote();
    } finally {
      e.target.disabled = false;
    }
  };

  document.getElementById("save-reg").onclick = async () => {
    const name = document.getElementById("ed-name").value.trim();
    const ok = await confirmBox(
      t("edit.confirm_title"),
      th(l.running ? "edit.confirm_text_running_html" : "edit.confirm_text_html", { old: l.name, name }),
      t("edit.reregister")
    );
    if (!ok) return;
    const opts = {
      reg: {
        name,
        labels: ed.get(),
        work: document.getElementById("ed-work").value.trim(),
        no_default_labels: r ? !r.labels.some((x) => x.name === "self-hosted") : false,
        disable_update: document.getElementById("ed-noupd").checked,
        ephemeral: document.getElementById("ed-eph").checked,
        group: r?.group || "",
        replace: true,
      },
      service: { password: document.getElementById("ed-svcpw")?.value || "" },
    };
    await runOp(t("op.reregister", { name: l.name }), (op) => invoke("reconfigure_runner", { folder: l.folder, opts, op }));
  };

  const getMode = wireModeFields(document.getElementById("mode-box"), "ed");
  document.getElementById("save-mode").onclick = async (e) => {
    const m = getMode();
    const start = document.getElementById("mode-start").checked;
    if (m.mode === "service" && m.service.account === "user" && !m.service.password) {
      if (!(await confirmBox(t("svc.no_password_title"), t("svc.no_password_text"), t("act.continue_anyway")))) return;
    }
    e.target.disabled = true;
    S.busy[l.folder] = t("busy.setting_up");
    softRender();
    try {
      toast(await call("set_mode", { folder: l.folder, mode: m.mode, service: m.service, start }));
    } catch {
    } finally {
      delete S.busy[l.folder];
      e.target.disabled = false;
      await refreshLocal();
      renderDetail();
    }
  };

  if (l.scope?.kind === "org") {
    const sel = document.getElementById("ed-group");
    try {
      const groups = await call("runner_groups", { org: l.scope.path }, { quiet: true });
      sel.innerHTML = groups.map((g) => `<option value="${g.id}" ${g.name === r?.group ? "selected" : ""}>${esc(g.name)}${g.default ? ` (${t("edit.group_default")})` : ""}</option>`).join("");
      const btn = document.getElementById("save-group");
      sel.onchange = () => (btn.disabled = !r);
      btn.onclick = async () => {
        await call("move_to_group", { org: l.scope.path, groupId: +sel.value, runnerId: r.id });
        toast(t("toast.moved"));
        btn.disabled = true;
        refreshRemote();
      };
    } catch (e) {
      sel.innerHTML = `<option>${esc(String(e))}</option>`;
    }
  }
}

// ------------------------------------------------------------------ .env tab

async function mountEnv(body, l) {
  let vars = [];
  try {
    vars = await call("env_read", { folder: l.folder });
  } catch {}
  body.innerHTML = `<div class="card" style="margin-top:14px">
    <div class="card-head"><h2>${t("env.title")}</h2><span class="muted small">${th("env.sub", { path: `${l.dir}\\.env` })}</span></div>
    <div id="env-rows"></div>
    <div class="row" style="margin-top:6px">
      <div style="flex:0 0 auto"><button class="btn sm" id="env-add">${I.plus}${t("env.add")}</button></div>
      <span class="spacer"></span>
      <div style="flex:0 0 auto;display:flex;gap:8px">
        <button class="btn" id="env-save">${t("common.save")}</button>
        <button class="btn primary" id="env-save-restart" ${l.running ? "" : "hidden"}>${t("env.save_restart")}</button>
      </div>
    </div>
    <hr class="sep" style="margin:16px 0">
    <div class="small muted">${t("env.examples_html")}</div>
  </div>`;
  const rows = document.getElementById("env-rows");
  const addRow = (k = "", v = "") => {
    const d = document.createElement("div");
    d.className = "env-row";
    d.innerHTML = `<input type="text" placeholder="NAME" value="${esc(k)}" class="mono"><input type="text" placeholder="${esc(t("env.value"))}" value="${esc(v)}" class="mono"><button class="btn icon danger" aria-label="${esc(t("act.remove"))}">${I.trash}</button>`;
    d.querySelector("button").onclick = () => d.remove();
    rows.appendChild(d);
  };
  vars.forEach(([k, v]) => addRow(k, v));
  if (!vars.length) addRow();
  document.getElementById("env-add").onclick = () => {
    addRow();
    rows.lastElementChild.querySelector("input").focus();
  };
  const collect = () => [...rows.querySelectorAll(".env-row")].map((r) => [r.children[0].value.trim(), r.children[1].value]).filter(([k]) => k);
  const save = async (restart) => {
    await call("env_write", { folder: l.folder, vars: collect() });
    toast(t("toast.env_saved"));
    if (restart) quick(l.folder, "runner_restart", t("busy.restarting"));
  };
  document.getElementById("env-save").onclick = () => save(false);
  document.getElementById("env-save-restart").onclick = () => save(true);
}

// ------------------------------------------------------------------ create / register / delete

async function loadSuggestions() {
  if (S.suggest) return S.suggest;
  try {
    S.suggest = await invoke("suggestions");
  } catch {
    S.suggest = { repos: [], orgs: [] };
  }
  return S.suggest;
}

const scopePlaceholder = (kind) => t(kind === "repo" ? "scope.repo_ph" : "scope.org_ph");

function scopeFields(prefix, scope) {
  const kind = scope?.kind || "repo";
  return `<div class="field"><span class="lbl">${t("scope.register_for")}</span>
    <div class="row" style="gap:8px">
      <select id="${prefix}-kind" style="flex:0 0 170px"><option value="repo" ${kind === "repo" ? "selected" : ""}>${t("scope.repo")}</option><option value="org" ${kind === "org" ? "selected" : ""}>${t("scope.org")}</option></select>
      <select id="${prefix}-pick" data-want="${esc(scope?.path || "")}"></select>
    </div>
    <input type="text" id="${prefix}-path" placeholder="${esc(scopePlaceholder(kind))}" hidden>
    <span class="hint">${t("scope.admin_hint")}</span>
  </div>`;
}

const cleanPath = (v) => v.trim().replace(/^https:\/\/github\.com\//, "").replace(/\/$/, "");

// Repository / organization picker: a list of everything gh can see with admin rights,
// plus "Other …" for typing one by hand.
function wireScopeFields(root, prefix) {
  const kind = root.querySelector(`#${prefix}-kind`);
  const pick = root.querySelector(`#${prefix}-pick`);
  const path = root.querySelector(`#${prefix}-path`);
  const OTHER = "__other";
  let loading = true;
  const fill = () => {
    const want = pick.value && pick.value !== OTHER ? pick.value : pick.dataset.want || "";
    const sg = S.suggest || { repos: [], orgs: [] };
    const known = knownScopes().filter((s) => s.kind === kind.value).map((s) => s.path);
    const items = [...new Set([...known, ...(kind.value === "repo" ? sg.repos : sg.orgs)])];
    pick.innerHTML =
      items.map((x) => `<option value="${esc(x)}">${esc(x)}</option>`).join("") +
      (loading ? `<option disabled>${t("scope.loading")}</option>` : "") +
      `<option value="${OTHER}">${t("vars.other")}</option>`;
    if (want && items.includes(want)) pick.value = want;
    else if (want) {
      pick.value = OTHER;
      path.value = want;
    } else pick.value = items[0] || OTHER;
    path.placeholder = scopePlaceholder(kind.value);
    path.hidden = pick.value !== OTHER;
  };
  kind.onchange = () => {
    pick.dataset.want = "";
    pick.value = "";
    path.value = "";
    fill();
  };
  pick.onchange = () => {
    pick.dataset.want = pick.value === OTHER ? "" : pick.value;
    path.hidden = pick.value !== OTHER;
    if (!path.hidden) path.focus();
  };
  fill();
  loadSuggestions().then(() => {
    loading = false;
    fill();
    pick.dispatchEvent(new Event("change"));
  });
  return () => ({ kind: kind.value, path: pick.value === OTHER ? cleanPath(path.value) : pick.value });
}

const slug = (v) => v.toLowerCase().replace(/[^a-z0-9._-]+/g, "-").replace(/^[-.]+|[-.]+$/g, "");
const scopeBase = (path) => (path.split("/").pop() || "").trim();

// Suggested runner name: <repo>-<computer>[-n]; for an organization <org>-<computer>[-n].
function suggestName(scope) {
  const base = slug(scopeBase(scope?.path || "")) || "runner";
  const stem = `${base}-${S.info.computer}`.slice(0, 58);
  const taken = new Set(S.local.map((l) => (l.name || "").toLowerCase()));
  let name = stem, n = 1;
  while (taken.has(name.toLowerCase())) name = `${stem}-${++n}`;
  return name;
}

// Folder derived from the name, unique below the runner root.
function suggestFolder(name) {
  const stem = slug(name).slice(0, 58) || "runner";
  const taken = new Set(S.local.map((l) => l.folder.toLowerCase()));
  let f = stem, n = 1;
  while (taken.has(f)) f = `${stem}-${++n}`;
  return f;
}

async function openCreate() {
  let d;
  try {
    d = await invoke("create_defaults");
  } catch (e) {
    return toast(String(e), "err");
  }
  const pkg = d.packages[0];
  const initName = suggestName(knownScopes()[0]);
  const m = modal({
    title: t("create.title"),
    wide: true,
    body: `<div class="form">
      ${scopeFields("c", knownScopes()[0])}
      <div class="row">
        <div class="field"><label>${t("create.name")}</label><input type="text" id="c-name" value="${esc(initName)}" maxlength="64"><span class="hint">${t("create.name_hint")}</span></div>
        <div class="field"><label>${t("ov.folder")}</label><input type="text" id="c-folder" value="${esc(suggestFolder(initName))}" readonly><span class="hint mono">${esc(S.info.config.root)}\\…</span><label class="check" style="margin-top:2px"><input type="checkbox" id="c-expert"><span>${t("create.expert")}</span></label></div>
      </div>
      <div class="field"><span class="lbl">${t("col.labels")}</span><div id="c-labels"></div><span class="hint">${t("create.labels_hint_html")}</span></div>
      <div class="field"><span class="lbl">${t("ov.start_mode")}</span><div id="c-mode">${modeFields("c", "logon")}</div></div>
      <details>
        <summary class="small" style="cursor:pointer;color:var(--text-2)">${t("create.advanced")}</summary>
        <div class="form" style="margin-top:12px">
          <div class="row">
            <div class="field"><label>${t("ov.work")}</label><input type="text" id="c-work" value="_work"></div>
            <div class="field"><label>${t("create.group")}</label><input type="text" id="c-group" placeholder="Default"></div>
          </div>
          <label class="check"><input type="checkbox" id="c-replace" checked><span>${t("opt.replace")}<span class="hint">${t("opt.replace_hint")}</span></span></label>
          <label class="check"><input type="checkbox" id="c-nodef"><span>${t("opt.no_default_labels")}<span class="hint">${t("opt.no_default_labels_hint")}</span></span></label>
          <label class="check"><input type="checkbox" id="c-noupd"><span>${t("opt.no_update")}</span></label>
          <label class="check"><input type="checkbox" id="c-eph"><span>${t("opt.ephemeral")}<span class="hint">${t("opt.ephemeral_hint")}</span></span></label>
        </div>
      </details>
      <label class="check"><input type="checkbox" id="c-start" checked>${t("create.start_now")}</label>
      <div class="small muted">${pkg ? th("create.pkg_local_html", { file: pkg.file }) : t("create.pkg_download")}</div>
    </div>`,
    foot: `<button class="btn" data-close>${t("common.cancel")}</button><button class="btn primary" id="c-go">${I.plus}${t("create.go")}</button>`,
  });
  const getScope = wireScopeFields(m.el, "c");
  const labels = chipEditor(m.$("#c-labels"), []);
  const getMode = wireModeFields(m.$("#c-mode"), "c");
  const nameEl = m.$("#c-name"), folderEl = m.$("#c-folder"), expert = m.$("#c-expert");
  const syncFolder = () => {
    if (!expert.checked) folderEl.value = suggestFolder(nameEl.value);
  };
  expert.onchange = () => {
    folderEl.readOnly = !expert.checked;
    syncFolder();
  };
  nameEl.oninput = () => {
    nameEl.dataset.touched = "1";
    syncFolder();
  };
  // Picking another repo/org renames the runner (unless the name was typed by hand).
  const rescope = () => {
    if (!nameEl.dataset.touched) nameEl.value = suggestName(getScope());
    syncFolder();
  };
  for (const id of ["#c-kind", "#c-pick"]) m.$(id).addEventListener("change", rescope);
  m.$("#c-path").addEventListener("input", rescope);
  m.$("#c-go").onclick = async () => {
    const scope = getScope();
    if (!scope.path) return toast(t("create.need_scope"), "err");
    const md = getMode();
    const opts = {
      scope,
      folder: m.$("#c-folder").value.trim(),
      reg: {
        name: m.$("#c-name").value.trim(),
        labels: labels.get(),
        work: m.$("#c-work").value.trim(),
        group: m.$("#c-group").value.trim(),
        no_default_labels: m.$("#c-nodef").checked,
        replace: m.$("#c-replace").checked,
        disable_update: m.$("#c-noupd").checked,
        ephemeral: m.$("#c-eph").checked,
      },
      mode: md.mode,
      service: md.service,
      start: m.$("#c-start").checked,
    };
    m.close();
    await runOp(t("op.create", { name: opts.reg.name }), (op) => invoke("create_runner", { opts, op }));
  };
}

function openRegister(folder) {
  const l = S.local.find((x) => x.folder === folder);
  const m = modal({
    title: th("register.title", { folder }),
    body: `<div class="form">
      ${scopeFields("rg", knownScopes()[0])}
      <div class="field"><label>${t("create.name")}</label><input type="text" id="rg-name" value="${esc(S.info.computer)}-${esc(folder)}"></div>
      <div class="field"><span class="lbl">${t("col.labels")}</span><div id="rg-labels"></div></div>
      <label class="check"><input type="checkbox" id="rg-replace" checked>${t("opt.replace")}</label>
    </div>`,
    foot: `<button class="btn" data-close>${t("common.cancel")}</button><button class="btn primary" id="rg-go">${t("act.register")}</button>`,
  });
  const getScope = wireScopeFields(m.el, "rg");
  const labels = chipEditor(m.$("#rg-labels"), []);
  m.$("#rg-go").onclick = async () => {
    const scope = getScope();
    if (!scope.path) return toast(t("create.need_scope"), "err");
    const reg = { name: m.$("#rg-name").value.trim(), labels: labels.get(), work: l?.work || "_work", replace: m.$("#rg-replace").checked };
    m.close();
    await runOp(t("op.register", { folder }), (op) => invoke("register_existing", { folder, scope, reg, op }));
  };
}

function openDelete(folder) {
  const l = S.local.find((x) => x.folder === folder);
  if (!l) return;
  const r = remoteFor(l);
  const what = l.mode === "service" ? t("del.what_service") : l.mode === "logon" ? t("del.what_task") : "";
  const m = modal({
    title: th("del.title", { name: l.name || l.folder }),
    body: `<div class="form">
      ${r?.busy ? `<div class="banner warn"><span class="dot busy"></span><span>${t("del.busy")}</span></div>` : ""}
      <div style="line-height:1.55">${th("del.text_html", { what, dir: l.dir })}</div>
      <label class="check"><input type="checkbox" id="d-keep"><span>${t("del.keep")}<span class="hint">${t("del.keep_hint")}</span></span></label>
      <label class="check"><input type="checkbox" id="d-force"><span>${t("del.force")}<span class="hint">${t("del.force_hint")}</span></span></label>
    </div>`,
    foot: `<button class="btn" data-close>${t("common.cancel")}</button><button class="btn danger" id="d-go">${I.trash}${t("act.delete")}</button>`,
  });
  m.$("#d-go").onclick = async () => {
    const opts = { keep_folder: m.$("#d-keep").checked, force: m.$("#d-force").checked };
    m.close();
    if (S.detail === folder) S.detail = null;
    await runOp(t("op.delete", { name: l.name || l.folder }), (op) => invoke("delete_runner", { folder, opts, op }));
    render();
  };
}

function openRemoteLabels(scope, id) {
  const sr = S.remote.find((x) => sameScope(x.scope, scope));
  const r = sr?.runners.find((x) => x.id === id);
  if (!r) return;
  const m = modal({
    title: th("labels.title", { name: r.name }),
    body: `<div id="rl"></div>`,
    foot: `<button class="btn" data-close>${t("common.cancel")}</button><button class="btn primary" id="rl-go">${t("common.save")}</button>`,
  });
  const ed = chipEditor(m.$("#rl"), r.labels.filter((x) => x.custom).map((x) => x.name), r.labels.filter((x) => !x.custom).map((x) => x.name));
  m.$("#rl-go").onclick = async () => {
    await call("set_labels", { scope, id, labels: ed.get() });
    m.close();
    toast(t("toast.labels_saved"));
    refreshRemote();
  };
}

async function quick(folder, cmd, label) {
  S.busy[folder] = label;
  softRender();
  try {
    toast(await call(cmd, { folder }));
  } catch {
  } finally {
    delete S.busy[folder];
    await refreshLocal();
    setTimeout(refreshRemote, 2500);
  }
}

function runnerMenu(anchor, folder) {
  const l = S.local.find((x) => x.folder === folder);
  if (!l) return;
  const ghUrl = githubRunnerUrl(l);
  const items = [];
  if (l.configured && l.running) items.push({ label: t("act.restart"), icon: I.restart, run: () => quick(folder, "runner_restart", t("busy.restarting")) });
  items.push({ label: t("tab.logs"), icon: I.logs, run: () => openDetail(folder, "logs") });
  items.push({ label: t("tab.edit"), icon: I.edit, run: () => openDetail(folder, "edit") });
  items.push({ label: t("tab.env"), icon: I.env, run: () => openDetail(folder, "env") });
  items.push("-");
  items.push({ label: t("act.open_folder"), icon: I.folder, run: () => call("open_folder", { folder }) });
  if (ghUrl) items.push({ label: t("act.open_github"), icon: I.ext, run: () => call("open_url", { url: ghUrl }) });
  if (l.scope)
    items.push({
      label: t("nav.vars"),
      icon: I.env,
      run: () => {
        S.vars.scope = l.scope;
        S.vars.data = null;
        go("vars");
      },
    });
  items.push("-");
  items.push({ label: t("act.delete_dots"), icon: I.trash, danger: true, run: () => openDelete(folder) });
  openMenu(anchor, items);
}

function openDetail(folder, tab = "overview") {
  S.page = "runners";
  S.detail = folder;
  S.tab = tab;
  render();
}

// ------------------------------------------------------------------ variables & secrets

function renderVars() {
  const scopes = knownScopes();
  if (!S.vars.scope && scopes.length) S.vars.scope = scopes[0];
  const cur = S.vars.scope;
  const d = S.vars.data;
  const settingsUrl = cur ? `https://github.com/${cur.kind === "org" ? `organizations/${cur.path}` : cur.path}/settings/secrets/actions` : "";
  const curInList = cur && scopes.some((s) => sameScope(s, cur));
  const isOrg = cur?.kind === "org";
  main.innerHTML = `<div class="page">
    <div class="page-head">
      <div><h1>${t("nav.vars")}</h1><div class="sub">${t("vars.sub_html")}</div></div>
      <div class="actions">${cur ? `<button class="btn" data-act="url" data-url="${esc(settingsUrl)}">${I.ext}${t("act.on_github")}</button>` : ""}<button class="btn" data-act="vars-reload">${I.refresh}${t("act.reload")}</button></div>
    </div>
    <div class="card">
      <div class="row" style="align-items:flex-end">
        <div class="field"><label>${t("col.scope")}</label>
          <select id="v-scope">${scopes.map((s) => `<option value='${esc(JSON.stringify(s))}' ${sameScope(s, cur) ? "selected" : ""}>${t(s.kind === "org" ? "scope.org" : "scope.repo")}: ${esc(s.path)}</option>`).join("")}${cur && !curInList ? `<option selected>${esc(cur.path)}</option>` : ""}<option value="__other">${t("vars.other")}</option></select>
        </div>
        <div class="field hidden" id="v-other"><label>${t("vars.other_label")}</label>
          <div class="row" style="gap:8px"><select id="v-okind" style="flex:0 0 150px"><option value="repo">${t("scope.repo")}</option><option value="org">${t("scope.org")}</option></select><input type="text" id="v-opath" placeholder="${esc(scopePlaceholder("repo"))}"><button class="btn" id="v-ogo" style="flex:0 0 auto">${t("act.load")}</button></div>
        </div>
      </div>
    </div>
    ${
      !cur
        ? `<div class="card empty">${t("vars.choose")}</div>`
        : S.vars.loading || !d
          ? `<div class="card empty"><span class="spinner" style="margin:0 auto 10px;display:block"></span>${t("logs.loading")}</div>`
          : `
    <div class="card">
      <div class="card-head"><h2>${t("vars.variables")}</h2><span class="muted small">${t("vars.variables_sub")}</span><div class="actions"><button class="btn primary sm" data-act="var-new">${I.plus}${t("vars.new_variable")}</button></div></div>
      ${
        d.variables_error
          ? `<div class="banner err"><span>${esc(d.variables_error)}</span></div>`
          : !d.variables.length
            ? `<div class="muted small">${t("vars.no_variables")}</div>`
            : `
      <table class="table"><thead><tr><th>${t("col.name")}</th><th>${t("col.value")}</th>${isOrg ? `<th>${t("col.visibility")}</th>` : ""}<th>${t("col.changed")}</th><th></th></tr></thead><tbody>
      ${d.variables
        .map(
          (v, i) => `<tr><td class="mono"><b>${esc(v.name)}</b></td><td class="val" title="${esc(v.value)}">${esc(v.value)}</td>${isOrg ? `<td class="small">${esc(visLabel(v.visibility))}</td>` : ""}<td class="small muted nowrap">${fmtIso(v.updated)}</td>
        <td class="act"><button class="btn sm" data-act="var-edit" data-i="${i}">${I.edit}${t("tab.edit")}</button> <button class="btn sm icon danger" data-act="var-del" data-i="${i}" aria-label="${esc(t("act.delete"))}">${I.trash}</button></td></tr>`
        )
        .join("")}
      </tbody></table>`
      }
    </div>
    <div class="card">
      <div class="card-head"><h2>${t("vars.secrets")}</h2><span class="muted small">${t("vars.secrets_sub")}</span><div class="actions"><button class="btn primary sm" data-act="secret-new">${I.plus}${t("vars.new_secret")}</button></div></div>
      ${
        d.secrets_error
          ? `<div class="banner err"><span>${esc(d.secrets_error)}</span></div>`
          : !d.secrets.length
            ? `<div class="muted small">${t("vars.no_secrets")}</div>`
            : `
      <table class="table"><thead><tr><th>${t("col.name")}</th>${isOrg ? `<th>${t("col.visibility")}</th>` : ""}<th>${t("col.changed")}</th><th></th></tr></thead><tbody>
      ${d.secrets
        .map(
          (v, i) => `<tr><td class="mono"><b>${esc(v.name)}</b></td>${isOrg ? `<td class="small">${esc(visLabel(v.visibility))}</td>` : ""}<td class="small muted nowrap">${fmtIso(v.updated)}</td>
        <td class="act"><button class="btn sm" data-act="secret-edit" data-i="${i}">${I.edit}${t("vars.set_again")}</button> <button class="btn sm icon danger" data-act="secret-del" data-i="${i}" aria-label="${esc(t("act.delete"))}">${I.trash}</button></td></tr>`
        )
        .join("")}
      </tbody></table>`
      }
    </div>`
    }
  </div>`;
  const sel = document.getElementById("v-scope");
  sel.onchange = () => {
    if (sel.value === "__other") {
      document.getElementById("v-other").classList.remove("hidden");
      document.getElementById("v-opath").focus();
      return;
    }
    S.vars.scope = JSON.parse(sel.value);
    S.vars.data = null;
    loadVars();
  };
  const okind = document.getElementById("v-okind");
  okind.onchange = () => (document.getElementById("v-opath").placeholder = scopePlaceholder(okind.value));
  document.getElementById("v-ogo").onclick = () => {
    const path = cleanPath(document.getElementById("v-opath").value);
    if (!path) return;
    S.vars.scope = { kind: okind.value, path };
    S.vars.data = null;
    loadVars();
  };
  if (!scopes.length && !cur) document.getElementById("v-other").classList.remove("hidden");
  if (cur && !d && !S.vars.loading) loadVars();
}

const visLabel = (v) => (v === "all" ? t("vis.all") : v === "private" ? t("vis.private") : v === "selected" ? t("vis.selected") : v);

async function loadVars() {
  if (!S.vars.scope) return;
  S.vars.loading = true;
  if (S.page === "vars") renderVars();
  try {
    S.vars.data = await invoke("vars_list", { scope: S.vars.scope });
  } catch (e) {
    S.vars.data = { variables: [], secrets: [], variables_error: String(e), secrets_error: String(e) };
  }
  S.vars.loading = false;
  if (S.page === "vars") renderVars();
}

function visSelect(id, cur) {
  return `<div class="field"><label>${t("col.visibility")}</label><select id="${id}"><option value="all" ${cur === "all" ? "selected" : ""}>${t("vis.all")}</option><option value="private" ${cur === "private" ? "selected" : ""}>${t("vis.private")}</option></select></div>`;
}

function openVar(v) {
  const cur = S.vars.scope;
  const m = modal({
    title: v ? th("vars.edit_title", { name: v.name }) : t("vars.new_variable"),
    body: `<div class="form">
      <div class="field"><label>${t("col.name")}</label><input type="text" id="vv-name" class="mono" value="${esc(v?.name || "")}" placeholder="LOCAL_RUNNER"><span class="hint">${t("vars.name_hint_html")}</span></div>
      <div class="field"><label>${t("col.value")}</label><textarea id="vv-value" rows="4">${esc(v?.value || "")}</textarea></div>
      ${cur.kind === "org" ? visSelect("vv-vis", v?.visibility) : ""}
    </div>`,
    foot: `<button class="btn" data-close>${t("common.cancel")}</button><button class="btn primary" id="vv-go">${t("common.save")}</button>`,
  });
  m.$("#vv-go").onclick = async (e) => {
    e.target.disabled = true;
    try {
      await call("var_set", { scope: cur, oldName: v?.name || "", name: m.$("#vv-name").value.trim(), value: m.$("#vv-value").value, visibility: m.$("#vv-vis")?.value || "" });
      m.close();
      toast(t("toast.var_saved"));
      loadVars();
    } catch {
      e.target.disabled = false;
    }
  };
}

function openSecret(s) {
  const cur = S.vars.scope;
  const m = modal({
    title: s ? th("vars.secret_again_title", { name: s.name }) : t("vars.new_secret"),
    body: `<div class="form">
      <div class="field"><label>${t("col.name")}</label><input type="text" id="ss-name" class="mono" value="${esc(s?.name || "")}" ${s ? "readonly" : ""}></div>
      <div class="field"><label>${t("col.value")}</label><textarea id="ss-value" rows="5" placeholder="${esc(t("vars.secret_ph"))}"></textarea></div>
      ${cur.kind === "org" ? visSelect("ss-vis", s?.visibility) : ""}
    </div>`,
    foot: `<button class="btn" data-close>${t("common.cancel")}</button><button class="btn primary" id="ss-go">${t("common.save")}</button>`,
  });
  m.$("#ss-go").onclick = async (e) => {
    e.target.disabled = true;
    try {
      await call("secret_set", { scope: cur, name: m.$("#ss-name").value.trim(), value: m.$("#ss-value").value, visibility: m.$("#ss-vis")?.value || "" });
      m.close();
      toast(t("toast.secret_saved"));
      loadVars();
    } catch {
      e.target.disabled = false;
    }
  };
}

// ------------------------------------------------------------------ app settings

function renderSettings() {
  const cfg = S.info.config;
  main.innerHTML = `<div class="page">
    <div class="page-head"><div><h1>${t("nav.settings")}</h1><div class="sub">Runner Manager ${esc(S.info.version)}</div></div></div>
    <div class="card">
      <div class="card-head"><h2>${t("set.general")}</h2></div>
      <div class="form">
        <div class="row">
          <div class="field"><label>${t("set.language")}</label>
            <select id="s-lang">${LANGS.map(([c, n]) => `<option value="${c}" ${c === currentLang ? "selected" : ""}>${esc(n)}</option>`).join("")}</select>
          </div>
          <div class="field"><label>${t("set.refresh")}</label><input type="number" id="s-refresh" min="2" max="300" value="${cfg.refresh_secs}"></div>
        </div>
        <div class="field"><label>${t("set.root")}</label>
          <div class="row" style="gap:8px"><input type="text" id="s-root" value="${esc(cfg.root)}" class="mono"><button class="btn" style="flex:0 0 auto" data-act="folder" data-folder="">${I.folder}${t("act.open")}</button></div>
          <span class="hint">${t("set.root_hint")}</span>
        </div>
        <div class="field"><span class="lbl">${t("set.watch")}</span>
          <div id="s-scopes"></div>
          <div class="row" style="gap:8px;margin-top:6px"><select id="s-kind" style="flex:0 0 150px"><option value="repo">${t("scope.repo")}</option><option value="org">${t("scope.org")}</option></select><input type="text" id="s-path" placeholder="${esc(scopePlaceholder("repo"))}"><button class="btn" id="s-add" style="flex:0 0 auto">${I.plus}${t("act.add")}</button></div>
          <span class="hint">${t("set.watch_hint")}</span>
        </div>
        <div><button class="btn primary" id="s-save">${t("common.save")}</button></div>
      </div>
    </div>
    <div class="two">
      <div class="card">
        <div class="card-head"><h2>GitHub CLI</h2><div class="actions"><button class="btn sm" data-act="recheck-gh">${I.refresh}${t("act.check")}</button></div></div>
        <div id="s-gh">${ghBox()}</div>
      </div>
      <div class="card">
        <div class="card-head"><h2>${t("set.admin")}</h2></div>
        <div style="line-height:1.55">${
          S.info.admin
            ? `<span class="pill ok"><span class="dot ok"></span>${t("set.is_admin")}</span><div class="small muted" style="margin-top:8px">${t("set.is_admin_hint")}</div>`
            : `<span class="pill">${t("set.normal_user")}</span><div class="small muted" style="margin:8px 0 12px">${t("set.admin_hint")}</div><button class="btn" data-act="admin">${t("set.restart_admin")}</button>`
        }</div>
      </div>
    </div>
    <div class="card">
      <div class="card-head"><h2>${t("set.package")}</h2><span class="muted small">${t("set.package_sub")}</span><div class="actions"><button class="btn sm" id="s-dl">${I.refresh}${t("set.download_latest")}</button></div></div>
      <div id="s-pkg"><span class="spinner sm"></span></div>
    </div>
    <div class="card">
      <div class="card-head"><h2>${t("set.about")}</h2><span class="muted small">Runner Manager v${esc(S.info.version)} · GPL-3.0-or-later</span></div>
      <div class="small muted" style="line-height:1.55">${t("set.ai_disclaimer")}</div>
    </div>
  </div>`;

  document.getElementById("s-lang").onchange = (e) => changeLang(e.target.value);
  let scopes = [...cfg.scopes];
  const paintScopes = () => {
    document.getElementById("s-scopes").innerHTML = scopes.length
      ? scopes
          .map(
            (s, i) =>
              `<div class="list-row">${(s.kind === "org" ? I.org : I.repo).replace("<svg", '<svg class="scope-ico"')}<span class="mono">${esc(s.path)}</span><span class="muted small">${t(s.kind === "org" ? "scope.org" : "scope.repo")}</span><span class="spacer"></span><button class="btn sm icon danger" data-rm="${i}" aria-label="${esc(t("act.remove"))}">${I.trash}</button></div>`
          )
          .join("")
      : `<div class="muted small">${t("set.watch_none")}</div>`;
  };
  paintScopes();
  document.getElementById("s-scopes").onclick = (e) => {
    const b = e.target.closest("[data-rm]");
    if (b) {
      scopes.splice(+b.dataset.rm, 1);
      paintScopes();
    }
  };
  const kind = document.getElementById("s-kind");
  kind.onchange = () => (document.getElementById("s-path").placeholder = scopePlaceholder(kind.value));
  document.getElementById("s-add").onclick = () => {
    const p = cleanPath(document.getElementById("s-path").value);
    if (!p) return;
    if (!scopes.some((s) => s.kind === kind.value && s.path.toLowerCase() === p.toLowerCase())) scopes.push({ kind: kind.value, path: p });
    document.getElementById("s-path").value = "";
    paintScopes();
  };
  document.getElementById("s-save").onclick = async () => {
    const saved = await call("save_config", {
      cfg: { ...S.info.config, root: document.getElementById("s-root").value, refresh_secs: +document.getElementById("s-refresh").value || 5, scopes },
    });
    S.info.config = saved;
    toast(t("toast.settings_saved"));
    startLoop();
    refreshAll();
  };
  document.getElementById("s-dl").onclick = async () => {
    await runOp(t("op.download"), (op) => invoke("download_package", { op }));
    S.packages = null;
    if (S.page === "settings") paintPackages();
  };
  paintPackages();
}

async function paintPackages() {
  const box = document.getElementById("s-pkg");
  if (!box) return;
  try {
    S.packages = S.packages || (await invoke("packages"));
  } catch (e) {
    box.innerHTML = `<span class="muted">${esc(String(e))}</span>`;
    return;
  }
  const p = S.packages;
  if (!document.getElementById("s-pkg")) return;
  const newest = p.local[0]?.version;
  box.innerHTML = `<div class="small" style="margin-bottom:10px">${t("set.latest")}: ${
    p.latest
      ? `<b>${esc(p.latest.version)}</b> ${newest === p.latest.version ? `<span class="pill ok">${t("set.present")}</span>` : `<span class="pill warn">${t("set.not_downloaded")}</span>`}`
      : `<span class="muted">${esc(p.latest_error || "?")}</span>`
  }</div>
    ${
      p.local.length
        ? p.local.map((x) => `<div class="list-row"><span class="mono">${esc(x.file)}</span><span class="muted small">${fmtBytes(x.size)}</span><span class="spacer"></span><button class="btn sm icon danger" data-pkg="${esc(x.file)}" aria-label="${esc(t("act.delete"))}">${I.trash}</button></div>`).join("")
        : `<div class="muted small">${t("set.no_package")}</div>`
    }`;
  box.querySelectorAll("[data-pkg]").forEach(
    (b) =>
      (b.onclick = async () => {
        if (!(await confirmBox(t("set.pkg_delete_title"), th("set.pkg_delete_text_html", { file: b.dataset.pkg }), t("act.delete"), true))) return;
        await call("delete_package", { file: b.dataset.pkg });
        S.packages = null;
        paintPackages();
      })
  );
}

function ghBox() {
  const g = S.gh;
  if (!g) return '<span class="spinner sm"></span>';
  if (g.signed_in) return `<span class="pill ok"><span class="dot ok"></span>${th("gh.signed_in_as", { login: g.login })}</span><pre class="small muted mono" style="white-space:pre-wrap;margin:10px 0 0">${esc(g.detail.replace(/Token: \S+/g, "Token: ***"))}</pre>`;
  return `<span class="pill err"><span class="dot err"></span>${t(g.installed ? "gh.not_signed_in" : "gh.not_installed")}</span><div class="small" style="margin-top:10px;line-height:1.6">${g.installed ? t("gh.not_signed_in_html") : t("gh.missing_html")}</div>`;
}

function paintSide() {
  const g = S.gh;
  document.getElementById("side-gh").innerHTML = !g
    ? '<span class="spinner sm"></span><span>GitHub …</span>'
    : g.signed_in
      ? `<span class="dot ok"></span><span>${esc(g.login)}</span>`
      : `<span class="dot err"></span><span>${t(g.installed ? "gh.not_signed_in" : "gh.not_installed")}</span>`;
  document.getElementById("side-admin").innerHTML = S.info.admin ? `<span class="dot ok"></span><span>${t("set.admin")}</span>` : `<span class="dot"></span><span>${t("set.normal_user")}</span>`;
  document.getElementById("side-ver").textContent = `v${S.info.version}`;
  const ls = document.getElementById("side-lang");
  ls.innerHTML = LANGS.map(([c, n]) => `<option value="${c}" ${c === currentLang ? "selected" : ""}>${esc(n)}</option>`).join("");
}

async function recheckGh() {
  S.gh = null;
  paintSide();
  S.gh = await invoke("gh_status");
  paintSide();
  const b = document.getElementById("s-gh");
  if (b) b.innerHTML = ghBox();
  if (S.page === "runners" && !S.detail) renderList();
  if (S.gh.signed_in) refreshRemote();
}

async function changeLang(code) {
  if (!isLang(code) || code === currentLang) return;
  currentLang = code;
  invoke("set_lang", { lang: code });
  try {
    S.info.config = await invoke("save_config", { cfg: { ...S.info.config, lang: code } });
  } catch (e) {
    console.error(e);
  }
  applyI18n();
  paintSide();
  render();
}

// ------------------------------------------------------------------ events

function go(page) {
  S.page = page;
  if (page !== "runners") S.detail = null;
  render();
}

document.getElementById("nav").addEventListener("click", (e) => {
  const b = e.target.closest(".nav-item");
  if (!b) return;
  if (b.dataset.page === "runners") S.detail = null;
  go(b.dataset.page);
});
main.addEventListener("change", (e) => {
  if (e.target.id === "list-filter") {
    S.listFilter = e.target.value;
    renderList();
  }
});
document.getElementById("side-lang").addEventListener("change", (e) => changeLang(e.target.value));

const ACT = {
  "fold-group": (el) => toggleFold("g", el.dataset.key),
  "fold-runner": (el) => toggleFold("r", el.dataset.folder),
  refresh: () => {
    toast(t("toast.refreshing"), "ok", 1500);
    refreshAll();
  },
  create: () => openCreate(),
  open: (el) => openDetail(el.dataset.folder),
  back: () => {
    S.detail = null;
    render();
  },
  tab: (el) => {
    S.tab = el.dataset.tab;
    renderDetail();
  },
  start: (el) => quick(el.dataset.folder, "runner_start", t("busy.starting")),
  stop: async (el) => {
    const l = S.local.find((x) => x.folder === el.dataset.folder);
    if (l && remoteFor(l)?.busy && !(await confirmBox(t("stop.busy_title"), t("stop.busy_text"), t("act.stop_anyway"), true))) return;
    quick(el.dataset.folder, "runner_stop", t("busy.stopping"));
  },
  restart: (el) => quick(el.dataset.folder, "runner_restart", t("busy.restarting")),
  logs: (el) => openDetail(el.dataset.folder, "logs"),
  edit: (el) => openDetail(el.dataset.folder, "edit"),
  menu: (el) => runnerMenu(el, el.dataset.folder),
  delete: (el) => openDelete(el.dataset.folder),
  register: (el) => openRegister(el.dataset.folder),
  folder: (el) => call("open_folder", { folder: el.dataset.folder }),
  url: (el) => call("open_url", { url: el.dataset.url }),
  "recheck-gh": () => recheckGh(),
  admin: async () => {
    if (await confirmBox(t("set.restart_admin_title"), t("set.restart_admin_text"), t("act.restart"))) call("restart_as_admin", {});
  },
  "remote-delete": async (el) => {
    const scope = JSON.parse(el.dataset.scope);
    if (!(await confirmBox(t("remote.delete_title"), th("remote.delete_text_html", { name: el.dataset.name, scope: scope.path }), t("act.remove"), true))) return;
    await call("delete_remote", { scope, id: +el.dataset.id });
    toast(t("toast.removed"));
    refreshRemote();
  },
  "remote-labels": (el) => openRemoteLabels(JSON.parse(el.dataset.scope), +el.dataset.id),
  "vars-reload": () => {
    S.vars.data = null;
    loadVars();
  },
  "var-new": () => openVar(null),
  "var-edit": (el) => openVar(S.vars.data.variables[+el.dataset.i]),
  "var-del": async (el) => {
    const v = S.vars.data.variables[+el.dataset.i];
    if (!(await confirmBox(t("vars.del_var_title"), th("vars.del_var_text_html", { name: v.name, scope: S.vars.scope.path }), t("act.delete"), true))) return;
    await call("var_delete", { scope: S.vars.scope, name: v.name });
    toast(t("toast.var_deleted"));
    loadVars();
  },
  "secret-new": () => openSecret(null),
  "secret-edit": (el) => openSecret(S.vars.data.secrets[+el.dataset.i]),
  "secret-del": async (el) => {
    const s = S.vars.data.secrets[+el.dataset.i];
    if (!(await confirmBox(t("vars.del_secret_title"), th("vars.del_secret_text_html", { name: s.name, scope: S.vars.scope.path }), t("act.delete"), true))) return;
    await call("secret_delete", { scope: S.vars.scope, name: s.name });
    toast(t("toast.secret_deleted"));
    loadVars();
  },
};

main.addEventListener("click", (e) => {
  const el = e.target.closest("[data-act]");
  if (!el || el.disabled) return;
  const a = el.dataset.act;
  // the whole runner card opens the detail; its buttons do their own thing
  if (a === "open" && e.target.closest("button, a, input, select")) return;
  e.stopPropagation();
  const f = ACT[a];
  if (f) f(el, e);
});

document.addEventListener("keydown", (e) => {
  if (e.key === "F5") {
    e.preventDefault();
    refreshAll();
  }
});

// ------------------------------------------------------------------ start

let loopTimer = null, remoteTimer = null;
function startLoop() {
  clearInterval(loopTimer);
  clearInterval(remoteTimer);
  const secs = Math.max(2, S.info.config.refresh_secs || 5);
  loopTimer = setInterval(() => !document.hidden && refreshLocal(), secs * 1000);
  remoteTimer = setInterval(() => !document.hidden && refreshRemote(), Math.max(15, secs * 3) * 1000);
}

(async function init() {
  S.info = await invoke("app_info");
  currentLang = isLang(S.info.config.lang) ? S.info.config.lang : pickLang(navigator.language);
  invoke("set_lang", { lang: currentLang });
  applyI18n();
  paintSide();
  render();
  invoke("gh_status").then((g) => {
    S.gh = g;
    paintSide();
    if (S.page === "runners" && !S.detail) renderList();
  });
  await refreshLocal();
  render();
  refreshRemote();
  startLoop();
})();
