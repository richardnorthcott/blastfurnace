// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

// The server's dashboard page. It draws GET /v1/admin/dashboard, asked for
// as the signed-in admin with this browser's device key (bf.js, shared with
// the web client), or read-only through a link an app made
// (#link=…, see docs/protocol/admin.md). Text from the server is only ever
// set as text, never as HTML, and every request carries its own
// Authorization header: there is no cookie another site could ride on.

import { Device, secondFactor } from "/web/bf.js";

const EVERY = 10_000; // how often the numbers are fetched
const STALE = 30_000; // after this long without an answer they are stale
const HISTORY_EVERY = 300_000; // the week of samples changes slowly
const LINK_KEY = "bf-dashboard-session";

const $ = (id) => document.getElementById(id);
const embed = new URLSearchParams(location.search).get("embed") === "1";
let session = null; // {token, readOnly}
let last = null; // the last document
let history7 = null;
let historyAt = 0;
let updatedAt = 0;
let timer = 0;
let failing = "";
let busy = false;
let adminShown = false;
let teamsOff = false; // this server runs no other teams
let teamsDrawn = "";
// --- small things ------------------------------------------------------------

function el(tag, attrs = {}, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (v === true) e.setAttribute(k, "");
    else if (v !== false && v != null) e.setAttribute(k, v);
  }
  for (const k of kids) if (k != null) e.append(k);
  return e;
}
function svg(tag, attrs = {}, text) {
  const e = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  if (text != null) e.textContent = text;
  return e;
}

const UNKNOWN = "not known";
const num = (n) => (n == null ? UNKNOWN : n.toLocaleString());
function bytes(n) {
  if (n == null) return UNKNOWN;
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return `${i && n < 100 ? n.toFixed(1) : Math.round(n)} ${u[i]}`;
}
function span(s) {
  if (s < 90) return `${Math.round(s)} s`;
  if (s < 5400) return `${Math.round(s / 60)} min`;
  if (s < 129600) return `${Math.round(s / 3600)} h`;
  return `${Math.floor(s / 86400)} days`;
}
const ago = (ms) => (ms == null ? UNKNOWN : `${span(Math.max(0, (Date.now() - ms) / 1000))} ago`);
const clock = (ms) => new Date(ms).toLocaleTimeString();
const when = (ms) => new Date(ms).toLocaleString([], { weekday: "short", day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
const day = (ms) => new Date(ms).toLocaleDateString([], { year: "numeric", month: "short", day: "numeric" });

// A state in words, with a sign and a colour.
const STATES = {
  ok: ["ok", "✓", "OK"],
  warn: ["warn", "!", "Warning"],
  critical: ["critical", "✕", "Critical"],
  error: ["warn", "!", "Failing"],
  sign_in: ["warn", "!", "Needs sign-in"],
  pending: ["", "…", "Waiting"],
  off: ["", "–", "Off"],
  unknown: ["", "?", "Not known"],
};
function setState(e, key, words) {
  const [cls, sign, label] = STATES[key] || STATES.unknown;
  const text = words || label;
  if (e.dataset.shown === `${key} ${text}`) return e; // don't announce it again
  e.dataset.shown = `${key} ${text}`;
  e.className = `state ${cls}`;
  e.replaceChildren(el("span", { "aria-hidden": "true" }, sign), el("span", {}, text));
  return e;
}
const state = (key, words) => setState(el("span"), key, words);

const KEY_PLACES = {
  data: "In the data folder", env: "Given at start", file: "In a file elsewhere", keychain: "Keychain",
  systemd: "systemd credential", "aws-kms": "AWS key service", "gcp-kms": "Google key service", "azure-kms": "Azure key service",
};

function facts(id, rows) {
  $(id).replaceChildren(...rows.filter(Boolean).flatMap(([k, v]) => [el("dt", {}, k), el("dd", {}, v)]));
}

// A table with a caption, column headings and a heading for each row.
// columns: [[heading, row => text or node, numeric?]]
function table(caption, columns, rows, empty) {
  if (!rows.length) return el("p", { class: "muted" }, empty);
  return el("table", { class: "wide" },
    el("caption", {}, caption),
    el("thead", {}, el("tr", {}, ...columns.map(([h, , n]) => el("th", { scope: "col", class: n ? "num" : "" }, h)))),
    el("tbody", {}, ...rows.map((r) => el("tr", {}, ...columns.map(([h, f, n], i) =>
      el(i ? "td" : "th", { scope: i ? null : "row", "data-label": h, class: n ? "num" : "" }, f(r)))))));
}

// --- asking the server ---------------------------------------------------------

// These answer once their work is done: a team started, or backed up and
// checked before it is removed.
const slow = (path) => (path.startsWith("/v1/admin/teams") ? (path.endsWith("/remove") ? 3_600_000 : 120_000) : 20_000);

class HttpError extends Error {
  constructor(status, message) { super(message); this.status = status; }
}

async function api(method, path, body, token = session?.token) {
  const headers = {};
  if (token) headers.authorization = `Bearer ${token}`;
  if (body) headers["content-type"] = "application/json";
  const r = await fetch(path, {
    method, headers, cache: "no-store", credentials: "omit", redirect: "error",
    body: body ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(slow(path)),
  });
  const text = await r.text();
  let v;
  try { v = JSON.parse(text); } catch { v = { error: text }; }
  // Sensitive admin changes need the password typed in the last few
  // minutes: ask for it once, then try again.
  if (r.status === 403 && v.code === "reauth_required" && token && path !== "/v1/session/reauth") {
    const password = await askPassword();
    if (password) {
      try {
        await api("POST", "/v1/session/reauth", { password }, token);
      } catch (err) {
        if (err.code !== "mfa_required") throw err;
        const second = await secondFactor(() => api("POST", "/v1/passkeys/options", {}, token));
        if (!second) throw err;
        await api("POST", "/v1/session/reauth", { password, ...second }, token);
      }
      return api(method, path, body, token);
    }
  }
  if (!r.ok) { const e = new HttpError(r.status, v.error || r.statusText); e.code = v.code; e.warnings = v.warnings; e.body = v; throw e; }
  return v;
}

// --- signing in ------------------------------------------------------------------

// Takes everything about the server off the page.
function clear() {
  clearTimeout(timer);
  session = last = history7 = null;
  historyAt = updatedAt = 0;
  failing = "";
  adminShown = false;
  $("app").hidden = true;
  $("admin").hidden = true;
  $("invite-out").hidden = true;
  $("invite-code").value = "";
  if ($("confirm").open) $("confirm").close("no");
  if ($("reauth").open) $("reauth").close("no");
  if ($("access").open) $("access").close("no");
  choices = null;
  people = [];
  $("people-q").value = "";
  $("people-more").hidden = true;
  for (const id of ["server-name", "state", "updated", "alert-list", "tiles", "charts", "server-facts", "storage-facts", "run-facts", "ai-facts",
    "network-facts", "cert-table", "queue-table", "connector-table", "peer-table", "audit-state", "audit-table", "key-table", "people-table", "invite-access", "access-choice", "settings", "admin-result",
    "teams-text", "teams-result", "team-table"]) {
    $(id).replaceChildren();
    delete $(id).dataset.shown;
  }
  teamsOff = false;
  $("teams").hidden = true;
  hideTeamLink();
}

function showSignIn(error = "") {
  clear();
  $("gate").hidden = false;
  $("gate-message").hidden = true;
  $("signin-form").hidden = false;
  $("signin-error").textContent = error;
}

function showMessage(title, text, button, onclick) {
  clear();
  $("gate").hidden = false;
  $("signin-form").hidden = true;
  $("gate-message").hidden = false;
  $("gate-title").textContent = title;
  $("gate-text").textContent = text;
  $("gate-button").hidden = !button;
  $("gate-button").textContent = button || "";
  $("gate-button").onclick = onclick || null;
}

function linkEnded() {
  sessionStorage.removeItem(LINK_KEY);
  showMessage("This view has ended", "A dashboard link works once, and its view lasts an hour at most. Open the dashboard again from your app.");
}

$("signin-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const f = new FormData(e.target);
  $("signin-error").textContent = "";
  try {
    const key = await Device.key();
    const name = `Web browser (${navigator.userAgent.match(/(Firefox|Edg|Chrome|Safari)\/[\d.]+/)?.[0] || "unknown"})`;
    const handle = f.get("handle");
    const body = { handle, password: f.get("password"), device: { public: key.public, name } };
    let r;
    try { r = await api("POST", "/v1/login", body, null); } catch (err) {
      if (err.code !== "mfa_required") throw err;
      const second = await secondFactor(() => api("POST", "/v1/passkeys/options", { handle }, null));
      if (!second) throw err;
      r = await api("POST", "/v1/login", { ...body, ...second }, null);
    }
    await Device.setSession({ token: r.token, account: r.account, device: r.device });
    e.target.reset();
    open({ token: r.token, readOnly: false });
  } catch (err) {
    $("signin-error").textContent = err.message;
  }
});

async function signOut() {
  const token = session?.token;
  try { await api("POST", "/v1/logout", null, token); } catch { /* signed out here anyway */ }
  await Device.forget();
  showSignIn();
}
$("signout").addEventListener("click", signOut);

// --- refreshing --------------------------------------------------------------------

function open(s) {
  clear();
  session = s;
  $("gate").hidden = true;
  $("app").hidden = false;
  $("top").hidden = embed;
  $("signout").hidden = s.readOnly;
  $("body").hidden = true;
  setState($("state"), "unknown", "Loading…");
  $("offline").hidden = true;
  refresh();
}

async function refresh() {
  if (!session || busy) return;
  clearTimeout(timer);
  busy = true;
  const s = session;
  const withHistory = !history7 || Date.now() - historyAt > HISTORY_EVERY;
  try {
    const d = await api("GET", `/v1/admin/dashboard${withHistory ? "" : "?history=false"}`);
    if (s !== session) return; // signed out meanwhile
    if (d.history) { history7 = d.history; historyAt = Date.now(); }
    last = d;
    updatedAt = Date.now();
    failing = "";
    draw(d, withHistory);
    if (!s.readOnly) loadTeams();
    if (!adminShown && !s.readOnly) { adminShown = true; loadAdmin(); }
  } catch (err) {
    if (s !== session) return;
    if (err.status === 401) {
      if (s.readOnly) return linkEnded();
      await Device.forget();
      return showSignIn("Your session has ended. Please sign in again.");
    }
    if (err.status === 403) {
      return showMessage("Server admins only", "You are signed in, but this account doesn't look after this server.", "Sign out", () => { session = s; signOut(); });
    }
    failing = err.status ? `The server answered with an error (${err.status}).` : "The server can't be reached.";
  } finally {
    busy = false;
    freshness();
    if (session) {
      clearTimeout(timer);
      if (!document.hidden) timer = setTimeout(refresh, EVERY);
      if (s !== session) refresh();
    }
  }
}

// Says how old the numbers are, and marks them when they can't be trusted.
function freshness() {
  if (!session) return;
  const age = Date.now() - updatedAt;
  const stale = !updatedAt || age > STALE;
  $("updated").textContent = updatedAt ? `Last updated ${clock(updatedAt)} (${age < 2000 ? "just now" : ago(updatedAt)})` : "Not updated yet";
  const bad = Boolean(failing) || (stale && Boolean(updatedAt));
  $("offline").hidden = !bad;
  if (bad) {
    const why = failing || "No answer for a while.";
    const text = updatedAt ? `${why} What you see is from ${clock(updatedAt)}. Trying again.` : `${why} Trying again.`;
    if ($("offline").textContent !== text) $("offline").textContent = text;
  }
  $("body").classList.toggle("stale", bad);
  if (bad) setState($("state"), "unknown", failing && !failing.includes("answered") ? "Offline" : "Out of date");
  else if (last) overall(last);
}
setInterval(freshness, 1000);
$("refresh").addEventListener("click", refresh);
document.addEventListener("visibilitychange", () => { if (document.hidden) clearTimeout(timer); else refresh(); });

// --- drawing -------------------------------------------------------------------------

function overall(d) {
  const words = { ok: "All well", warn: "Needs attention", critical: "Critical" };
  setState($("state"), d.state, words[d.state]);
}

function tile(label, big, small) {
  return el("div", {}, el("dt", {}, label), el("dd", { class: "big" }, big), el("dd", { class: "muted small" }, small));
}

const money = (list) => (list.length
  ? list.map((s) => `${s.amount.toLocaleString([], { minimumFractionDigits: 2, maximumFractionDigits: 2 })} ${s.currency}`).join(" + ")
  : "None");

function draw(d, withHistory) {
  $("body").hidden = false;
  $("server-name").textContent = d.server.name;
  overall(d);

  // A link is only followed when it is one of this page's own sections.
  $("alert-list").replaceChildren(...d.alerts.map((a) => {
    const to = /^#[a-z]+$/.test(a.link || "") && $(a.link.slice(1));
    return el("li", {}, state(a.level), el("span", {}, a.message, to ? " " : null, to ? el("a", { href: a.link }, "Show") : null));
  }));

  const c = d.counts;
  const queued = d.queues.reduce((n, q) => n + (q.waiting || 0), 0);
  $("tiles").replaceChildren(
    tile("People active today", num(c.people.active_24h), `of ${num(c.people.total)}`),
    tile("Agents active today", num(c.agents.active_24h), `of ${num(c.agents.total)}`),
    tile("Devices seen today", num(c.devices.active_24h), `of ${num(c.devices.total)}`),
    tile("Events in the last hour", num(d.events.last_hour), `${num(d.events.last_24h)} in the last day`),
    tile("Agent runs now", num(d.runs.running), `${num(d.runs.queued)} queued, ${num(d.runs.failed_24h)} failed today`),
    tile("Waiting to go out", num(queued), "in all queues"),
    tile("AI spend this month", money(d.ai.spend), d.ai.unpriced_calls ? `${num(d.ai.unpriced_calls)} calls have no price` : "by this server's records"),
  );

  facts("server-facts", [
    ["Version", `${d.server.version} (protocol ${d.server.protocol})`],
    ["Up for", span(d.server.uptime_seconds)],
    ["Public address", d.server.public_url || UNKNOWN],
    ["Memory, at most", bytes(d.server.memory_peak_bytes)],
    ["Spaces", num(c.spaces.total)],
    ["Problems logged", `${num(d.problems.errors_1h)} errors, ${num(d.problems.warnings_1h)} warnings in the last hour`],
  ]);
  facts("storage-facts", [
    ["All data", bytes(d.storage.data_bytes)],
    ["Database", bytes(d.storage.database_bytes)],
    ["Encrypted logs", bytes(d.storage.log_bytes)],
    ["Free disk", bytes(d.storage.disk_free_bytes)],
    d.storage.key ? ["Database key", KEY_PLACES[d.storage.key.place] || d.storage.key.place] : null,
    d.storage.backup ? ["Last backup", d.storage.backup.made_at ? ago(d.storage.backup.made_at) : "None made here"] : null,
    d.storage.backup?.made_at ? ["Last checked backup", d.storage.backup.checked_at ? ago(d.storage.backup.checked_at) : "Never"] : null,
  ]);
  const states = Object.entries(d.runs.by_state);
  facts("run-facts", states.length
    ? states.map(([k, n]) => [k.replaceAll("_", " ").replace(/^./, (x) => x.toUpperCase()), num(n)]).concat([["Failed today", num(d.runs.failed_24h)]])
    : [["Runs", "None yet"]]);
  facts("ai-facts", [
    ["Server AI", d.ai.on ? [d.ai.provider, d.ai.model].filter(Boolean).join(" ") : "Off"],
    ["Spend", money(d.ai.spend)],
    ["Tokens in", num(d.ai.tokens_in)],
    ["Tokens out", num(d.ai.tokens_out)],
    d.ai.unpriced_calls ? ["No price known", `${num(d.ai.unpriced_calls)} calls`] : null,
  ]);

  const n = d.network;
  const on = (p) => (p == null ? UNKNOWN : p.on ? "On" : p.wanted ? "Couldn't start" : "Off");
  facts("network-facts", [
    ["Listening on", n.listeners ? n.listeners.join(", ") : UNKNOWN],
    ["Tailscale", on(n.tailscale)],
    ["Local network (Bonjour)", on(n.bonjour)],
    ["Discovery peers", num(n.discovery_peers)],
  ]);
  $("cert-table").replaceChildren(table("Certificates", [
    ["Certificate", (x) => x.name],
    ["Expires", (x) => (x.expires_at ? day(x.expires_at) : UNKNOWN)],
    ["Days left", (x) => num(x.days_left), true],
  ], n.certificates, "No certificate was given to the server. If it has HTTPS, something in front of it provides that."));

  $("queue-table").replaceChildren(table("What waits to go out, and what failed in the last day", [
    ["Queue", (q) => q.label],
    ["Waiting", (q) => num(q.waiting), true],
    ["Failed today", (q) => num(q.failed_24h), true],
    ["Longest wait", (q) => (q.oldest_at ? span((d.at - q.oldest_at) / 1000) : q.waiting == null ? (q.last_at ? `last sent ${ago(q.last_at)}` : UNKNOWN) : "None")],
  ], d.queues, "No queues."));

  const cn = d.connectors;
  $("connector-table").replaceChildren(
    table(`${num(cn.total)} connected, ${num(cn.failing)} with problems` + (cn.items.length < cn.total ? ` (${cn.items.length} shown)` : ""), [
      ["Name", (x) => x.name],
      ["Kind", (x) => x.label],
      ["State", (x) => state(x.state)],
      ["Last success", (x) => ago(x.last_success_at)],
      ["Problem", (x) => (x.error ? x.error.message : "None")],
    ], cn.items, "Nothing is connected."),
    el("p", { class: "muted" }, `${num(cn.ai_apps)} Claude or ChatGPT connectors belong to people.`));

  $("peer-table").replaceChildren(d.federation.on
    ? table("Servers this one shares spaces with", [
      ["Server", (p) => p.domain],
      ["State", (p) => state(p.state)],
      ["Spaces", (p) => num(p.spaces), true],
      ["Waiting", (p) => num(p.waiting), true],
      ["Last fetched", (p) => ago(p.last_sync_at)],
      ["Problem", (p) => (p.error ? p.error.message : "None")],
    ], d.federation.peers, "On, with no partners yet.")
    : el("p", { class: "muted" }, "Off."));

  $("audit-state").replaceChildren(
    state(d.audit.intact ? "ok" : "critical", d.audit.intact ? "Chain intact" : "Altered"),
    ` ${num(d.audit.entries)} entries, checked ${ago(d.audit.checked_at)}`);
  $("audit-table").replaceChildren(table("Latest entries", [
    ["What", (x) => x.action.replaceAll("_", " ")],
    ["Who", (x) => x.actor || "Not shown"],
    ["When", (x) => when(x.at)],
  ], d.audit.recent, "Nothing yet."));

  if (withHistory) charts();
}

// --- charts ----------------------------------------------------------------------------

const CHARTS = [
  { key: "events", title: "Events each hour", kind: "bar", unit: "events", show: num },
  { key: "people", title: "People writing each hour", kind: "bar", unit: "people", show: num },
  { key: "runs_failed", title: "Failed agent runs each hour", kind: "bar", unit: "runs", show: num },
  { key: "waiting", title: "Waiting to go out", kind: "line", unit: "items", show: num },
  { key: "data_bytes", title: "Size of the server's data", kind: "line", unit: "", show: bytes },
  { key: "disk_free_bytes", title: "Free disk", kind: "line", unit: "", show: bytes },
];

// A round number at or above v, for the top of an axis.
function roundUp(v, binary) {
  if (v <= 4) return binary ? Math.max(v, 1) : 4;
  const unit = binary ? 1024 ** Math.floor(Math.log(v) / Math.log(1024)) : 1;
  const x = v / unit;
  const p = 10 ** Math.floor(Math.log10(x));
  const m = [1, 2, 4, 6, 8, 10].find((k) => k * p >= x);
  return m * p * unit;
}

function charts() {
  if (!history7) return;
  // Keep the tables people opened open.
  const opened = new Set([...document.querySelectorAll(".chart details[open]")].map((x) => x.dataset.key));
  $("charts").replaceChildren(...CHARTS.map((c) => {
    const pts = history7.samples.filter((s) => s[c.key] != null).map((s) => ({ at: s.at, v: s[c.key] }));
    const fig = el("figure", { class: "chart" }, el("figcaption", {}, c.title));
    if (!pts.length) {
      fig.append(el("p", { class: "muted" }, "No samples yet, or this server can't measure it."));
      return fig;
    }
    const peak = pts.reduce((a, b) => (b.v > a.v ? b : a));
    const g = svg("svg", { role: "img", "aria-label": `${c.title}, last 7 days: latest ${c.show(pts.at(-1).v)} ${c.unit}, highest ${c.show(peak.v)} ${c.unit} at ${when(peak.at)}. The table below has every hour.` });
    const box = el("div", {});
    fig.append(g, el("details", { "data-key": c.key, open: opened.has(c.key) }, el("summary", {}, "Show as a table"), box));
    const t = table(c.title, [["Hour", (p) => when(p.at)], [c.unit || "Size", (p) => c.show(p.v), true]], [...pts].reverse(), "");
    t.className = "";
    box.append(t);
    requestAnimationFrame(() => plot(g, c, pts));
    return fig;
  }));
}

function plot(g, c, pts) {
  const W = g.clientWidth, H = g.clientHeight;
  if (!W) return;
  const L = 52, R = 8, T = 8, B = 22;
  const step = history7.step_ms;
  const end = Math.max(Math.floor(last.at / step) * step, pts.at(-1).at) + step;
  const start = end - history7.hours * step;
  const top = roundUp(Math.max(...pts.map((p) => p.v)), c.show === bytes);
  const x = (at) => L + ((at - start) / (end - start)) * (W - L - R);
  const y = (v) => T + (1 - v / top) * (H - T - B);
  g.setAttribute("viewBox", `0 0 ${W} ${H}`);
  g.replaceChildren();
  for (const v of [0, top / 2, top]) {
    g.append(svg("line", { class: v ? "grid" : "axis", x1: L, x2: W - R, y1: y(v), y2: y(v) }),
      svg("text", { x: L - 6, y: y(v) + 4, "text-anchor": "end" }, c.show(v)));
  }
  const d = new Date(start);
  d.setHours(24, 0, 0, 0);
  const every = W < 420 ? 2 : 1;
  for (let i = 0; d.getTime() < end; i++, d.setDate(d.getDate() + 1)) {
    const px = x(d.getTime());
    g.append(svg("line", { class: "axis", x1: px, x2: px, y1: H - B, y2: H - B + 4 }));
    if (i % every === 0 && px < W - 24) g.append(svg("text", { x: px, y: H - 6, "text-anchor": "middle" }, d.toLocaleDateString([], { weekday: "short", day: "numeric" })));
  }
  const w = (W - L - R) / history7.hours;
  if (c.kind === "bar") {
    const bw = Math.max(1, w - (w > 4 ? 2 : w > 2 ? 1 : .4));
    for (const p of pts) {
      if (p.v) g.append(svg("rect", { class: "bar", x: x(p.at) + (w - bw) / 2, y: Math.min(y(p.v), y(0) - 1), width: bw, height: Math.max(1, y(0) - y(p.v)), rx: Math.min(2, bw / 3) }));
    }
  } else {
    // A gap where the server wasn't running, not a line across it.
    let path = "";
    pts.forEach((p, i) => { path += `${i && p.at - pts[i - 1].at <= step ? "L" : "M"}${x(p.at) + w / 2} ${y(p.v)}`; });
    const e = pts.at(-1);
    g.append(svg("path", { class: "line", d: path }), svg("circle", { class: "dot", cx: x(e.at) + w / 2, cy: y(e.v), r: 4 }));
  }
  const hair = svg("line", { class: "hair", y1: T, y2: H - B, visibility: "hidden" });
  g.append(hair);
  const tip = $("tip");
  g.onpointermove = (ev) => {
    const r = g.getBoundingClientRect();
    const at = start + ((ev.clientX - r.left - L) / (W - L - R)) * (end - start) - step / 2;
    const p = pts.reduce((a, b) => (Math.abs(b.at - at) < Math.abs(a.at - at) ? b : a));
    const px = x(p.at) + w / 2;
    hair.setAttribute("x1", px);
    hair.setAttribute("x2", px);
    hair.setAttribute("visibility", "visible");
    tip.textContent = `${when(p.at)}: ${c.show(p.v)} ${c.unit}`;
    tip.hidden = false;
    tip.style.left = `${Math.max(4, Math.min(r.left + px + 10, innerWidth - tip.offsetWidth - 4))}px`;
    tip.style.top = `${Math.max(4, r.top - 6)}px`;
  };
  g.onpointerleave = () => { tip.hidden = true; hair.setAttribute("visibility", "hidden"); };
}

let width = innerWidth;
addEventListener("resize", () => {
  if (innerWidth === width || !last) return;
  width = innerWidth;
  charts();
});

// --- teams ----------------------------------------------------------------------------------

const TEAM_STATES = {
  running: ["ok", "Running"], starting: ["pending", "Starting"], stopping: ["pending", "Stopping"], removing: ["pending", "Being removed"],
  paused: ["off", "Paused"], failed: ["critical", "Stopped"],
};

// How big a new, empty team is: measured with a release build (docs/RUNNING.md).
const TEAM_BYTES = 40 * 1024 * 1024;

function hideTeamLink() {
  $("team-link").hidden = true;
  $("team-link-url").value = "";
}

function showTeamLink(name, r) {
  $("team-link").hidden = false;
  $("team-link-title").textContent = `${name} needs its first admin`;
  $("team-link-text").textContent = `Send this link to whoever will run ${name}, or open it yourself. It works once, within ${r.days} days, and makes them that team's admin. You look after the server; you don't get into the team with it.`;
  $("team-link-url").value = r.setup_link;
  $("team-link-url").select();
}

async function loadTeams() {
  if (teamsOff) return;
  const s = session;
  let v;
  try {
    v = await api("GET", "/v1/admin/teams");
  } catch (err) {
    // A server without other teams, or a team on someone's server.
    if (err.status === 404) teamsOff = true;
    return;
  }
  if (s === session) drawTeams(v);
}

function drawTeams(v) {
  const shown = JSON.stringify(v.teams.map((t) => ({ ...t, memory_bytes: Math.round((t.memory_bytes || 0) / 1e6) })));
  const first = $("teams").hidden;
  $("teams").hidden = false;
  const m = v.memory;
  const each = m.each_bytes || TEAM_BYTES;
  $("teams-text").textContent = v.teams.length > 1
    ? `Each team has a database, people and admins of its own, and none can see another. The added teams use ${bytes(m.teams_bytes)} of memory now, about ${bytes(each)} each. Backups go to ${v.backups.folder}${v.backups.key_on_same_disk ? ", with their keys on the same disk: copy both elsewhere" : ""}.`
    : "This server can run more teams, each with a database, people and admins of its own. None can see another.";
  $("team-cost").textContent = `Each team is a server of its own, so it uses memory all the time: about ${bytes(each)}, more when it is busy. Pausing a team frees it.`;
  $("team-address-help").textContent = v.address.help
    || "Leave it empty to use this server's address with a port of its own.";
  document.forms["team-form"].address.required = v.address.needed;
  if (first) document.forms["team-form"].listed.checked = v.new_listed;
  if (shown === teamsDrawn && !first) return; // keep the focus where it is
  teamsDrawn = shown;
  const wanted = location.hash.startsWith("#teams/") ? decodeURIComponent(location.hash.slice(7)) : "";
  $("team-table").replaceChildren(table("Teams", [
    ["Team", (t) => el("span", {}, t.name, t.main ? el("span", { class: "muted small" }, "The first team, this server itself") : null,
      t.url ? el("span", { class: "muted small" }, t.url) : null,
      t.forward_to ? el("span", { class: "muted small" }, `Pass its name on to ${t.forward_to}`) : null)],
    ["State", (t) => {
      const [k, w] = TEAM_STATES[t.state] || ["unknown", t.state];
      const health = t.state === "running" && t.health !== "ok" ? el("span", { class: "muted small" }, t.main ? "See Alerts above" : t.health === "critical" ? "Something is badly wrong; its admins see what" : "Its admins have something to look at") : null;
      return el("span", {}, state(t.state === "running" && t.health !== "ok" ? t.health : k, w), health,
        t.reason ? el("span", { class: "small" }, t.reason) : null,
        t.needs_admin ? el("span", { class: "small" }, "Waiting for its first admin") : null);
    }],
    ["People", (t) => num(t.people), true],
    ["Data", (t) => bytes(t.data_bytes), true],
    ["Memory", (t) => bytes(t.memory_bytes), true],
    ["Last backup", (t) => (t.backup.running ? "Running now" : t.backup.at == null ? "None"
      : t.backup.ok ? `${ago(t.backup.at)}${t.backup.checked ? ", checked" : ""}` : `Failed ${ago(t.backup.at)}: ${t.backup.error}`)],
    ["Actions", (t) => el("div", { class: "row" }, ...teamActions(t))],
  ], v.teams, ""));
  [...$("team-table").querySelectorAll("tbody tr")].forEach((r, i) => {
    r.id = `team-${v.teams[i].id}`;
    if (v.teams[i].id === wanted) {
      r.className = "chosen";
      if (first) r.scrollIntoView({ block: "center" });
    }
  });
}

function teamActions(t) {
  const post = (what, body) => api("POST", `/v1/admin/teams/${encodeURIComponent(t.id)}/${what}`, body);
  const button = (what, label, title, text, yes, f) => (t.can.includes(what)
    ? el("button", { class: "quiet", "aria-label": `${label}: ${t.name}`, onclick: (e) => teamAct(e.target, title, text, yes, f) }, label) : null);
  return [
    button("setup-link", "New admin link", `Make a new link for ${t.name}?`, "The link made before stops working.", "Make a link", async () => {
      showTeamLink(t.name, await post("setup-link"));
      return "";
    }),
    button("backup", "Back up", `Back up ${t.name}?`, "The team goes on working meanwhile. The backup is encrypted, and checked once it's made.", "Back up", async () => {
      await post("backup");
      return `Backing up ${t.name}. The list says when it's done.`;
    }),
    button("pause", "Pause", `Pause ${t.name}?`, `Everyone in ${t.name} is disconnected and can't reach it until it is resumed. Nothing is lost.`, "Pause", async () => {
      await post("pause");
      return `${t.name} is paused.`;
    }),
    button("resume", "Resume", `Resume ${t.name}?`, "The team starts again at the same address.", "Resume", async () => {
      await post("resume");
      return `${t.name} is starting.`;
    }),
    button("restart", "Restart", `Restart ${t.name}?`, `Everyone in ${t.name} is disconnected for a few seconds. The other teams aren't.`, "Restart", async () => {
      await post("restart");
      return `${t.name} is restarting.`;
    }),
    !t.can.includes("listed") ? null
      : el("button", { class: "quiet", "aria-label": `${t.listed ? "Hide" : "Show"} ${t.name} when signing in`, onclick: (e) => teamAct(e.target,
        t.listed ? `Hide ${t.name}?` : `Show ${t.name}?`,
        t.listed ? "People choosing a team to sign in to no longer see it. Its address and invites work as before." : "Anyone who can reach this server sees its name and address when choosing a team to sign in to.",
        t.listed ? "Hide" : "Show", async () => {
          await api("PUT", `/v1/admin/teams/${encodeURIComponent(t.id)}`, { listed: !t.listed });
          return t.listed ? `${t.name} is hidden.` : `${t.name} is shown.`;
        }) }, t.listed ? "Hide" : "Show"),
    button("remove", "Remove", `Remove ${t.name}?`,
      `Everyone loses access to ${t.name}. It is stopped, backed up and checked first, and its folder is kept on this server, so it can be brought back. If the backup fails, nothing is removed.`,
      "Remove the team", async () => {
        const r = await post("remove", { confirm: t.name });
        hideTeamLink();
        return `${t.name} is removed. ${r.backup ? `Its backup is ${r.backup}, and its` : "Its"} folder is ${r.folder}.`;
      }),
  ].filter(Boolean);
}

// As act, saying what came of it beside the teams.
async function teamAct(button, title, text, yes, f) {
  await act(button, title, text, yes, f, $("teams-result"), yes === "Remove the team" ? title.slice(7, -1) : "");
  if (session) loadTeams();
}

$("team-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const form = e.target;
  const button = form.querySelector("button");
  const out = $("teams-result");
  button.disabled = true;
  out.className = "";
  out.textContent = "Making the team…";
  hideTeamLink();
  try {
    const name = form.name.value.trim();
    const r = await api("POST", "/v1/admin/teams", { name, address: form.address.value.trim() || undefined, listed: form.listed.checked });
    form.name.value = form.address.value = "";
    $("team-new").open = false;
    out.textContent = r.setup_link ? `${name} is made.` : `${name} is made, but isn't running yet. Once it runs, make its first admin's link from the list.`;
    if (r.setup_link) showTeamLink(name, r);
  } catch (err) {
    out.className = "error";
    out.textContent = `The team wasn't made: ${err.message}`;
  } finally {
    button.disabled = false;
    if (session) loadTeams();
  }
});

// --- administration ------------------------------------------------------------------------

// The password, typed hidden, or "" when cancelled.
function askPassword() {
  const d = $("reauth");
  const input = $("reauth-password");
  input.value = "";
  d.returnValue = "no";
  d.showModal();
  input.focus();
  return new Promise((ok) => {
    d.addEventListener("close", () => {
      const v = d.returnValue === "yes" ? input.value : "";
      input.value = "";
      ok(v);
    }, { once: true });
  });
}

// typed: a word to type before the answer can be yes.
function ask(title, text, yes, typed = "") {
  const d = $("confirm");
  $("confirm-title").textContent = title;
  $("confirm-text").textContent = text;
  $("confirm-yes").textContent = yes;
  $("confirm-typed").hidden = !typed;
  $("confirm-typed-label").textContent = typed ? `Type ${typed} to go on` : "";
  $("confirm-input").value = "";
  $("confirm-yes").disabled = Boolean(typed);
  $("confirm-input").oninput = (e) => { $("confirm-yes").disabled = e.target.value.trim() !== typed; };
  d.returnValue = "no";
  d.showModal();
  return new Promise((ok) => { d.addEventListener("close", () => ok(d.returnValue === "yes"), { once: true }); });
}

// Runs one admin action after its question was answered, and says what came of it.
async function act(button, title, text, yes, f, out = $("admin-result"), typed = "") {
  if (!(await ask(title, text, yes, typed)) || !session) return;
  button.disabled = true;
  out.className = "";
  out.textContent = "Working…";
  try {
    out.textContent = await f();
    refresh();
  } catch (err) {
    out.className = "error";
    out.textContent = `That didn't work: ${err.message}`;
  } finally {
    button.disabled = false;
  }
}

async function loadAdmin() {
  $("admin").hidden = false;
  try {
    const [st, keys, up] = await Promise.all([api("GET", "/v1/admin/settings"), api("GET", "/v1/admin/keys"), api("GET", "/v1/admin/upkeep")]);
    if (!session) return;
    showSettings(st.settings);
    showKeys(keys);
    showUpkeep(up);
    choices = await api("GET", "/v1/admin/access");
    if (!session) return;
    inviteAreas = accessForm($("invite-access"), "What they can use", null);
    await findPeople();
    await openLinked();
  } catch (err) {
    $("admin-result").className = "error";
    $("admin-result").textContent = `Settings couldn't be read: ${err.message}`;
  }
}

// --- people and what they can use ---

let choices = null; // the areas and ready-made choices the server has
let people = [];
let inviteAreas = () => null;

const areaName = (id) => choices.areas.find((a) => a.id === id)?.name ?? id;
const same = (a, b) => a.length === b.length && a.every((x) => b.includes(x));
function accessWords(areas) {
  if (!areas) return "Everything";
  return choices.presets.find((p) => same(p.areas, areas))?.name ?? areas.map(areaName).join(", ");
}

// A choice of access in `box`; returns what reads it: a list of areas, null
// for everything, or undefined while no area is ticked.
function accessForm(box, label, areas) {
  const id = `${box.id}-kind`;
  const preset = areas && choices.presets.find((p) => same(p.areas, areas));
  const kind = el("select", { id }, el("option", { value: "all" }, "Everything"),
    ...choices.presets.map((p) => el("option", { value: `p:${p.id}` }, p.name)), el("option", { value: "some" }, "Chosen areas"));
  kind.value = !areas ? "all" : preset ? `p:${preset.id}` : "some";
  const boxes = choices.areas.map((a) => {
    const c = el("input", { type: "checkbox", value: a.id });
    c.checked = Boolean(areas?.includes(a.id));
    return c;
  });
  const about = el("p", { class: "muted small" });
  const list = el("div", { class: "areas", role: "group", "aria-label": "Areas" },
    ...choices.areas.map((a, i) => el("label", {}, boxes[i], el("span", {}, `${a.name}: ${a.about}`))));
  const show = () => {
    const p = choices.presets.find((x) => `p:${x.id}` === kind.value);
    about.textContent = kind.value === "all" ? "As every member: open workspaces, the Library, agents and the rest, within the workspaces they are in."
      : p ? p.about : "Only what you tick, and direct messages.";
    list.hidden = kind.value !== "some";
  };
  kind.addEventListener("change", show);
  show();
  box.replaceChildren(el("label", { for: id }, label), kind, about, list);
  return () => {
    if (kind.value === "all") return null;
    const p = choices.presets.find((x) => `p:${x.id}` === kind.value);
    const picked = p ? p.areas : boxes.filter((b) => b.checked).map((b) => b.value);
    return picked.length ? picked : undefined;
  };
}

async function findPeople(after = "") {
  const q = $("people-q").value.trim();
  const r = await api("GET", `/v1/admin/members?limit=50&q=${encodeURIComponent(q)}&after=${encodeURIComponent(after)}`);
  if (!session) return;
  people = after ? [...people, ...r.members] : r.members;
  $("people-more").hidden = !r.next;
  $("people-more").onclick = () => findPeople(r.next).catch(peopleError);
  $("people-table").replaceChildren(table(`People (${num(r.total)})`, [
    ["Name", (m) => `${m.name || m.handle} (@${m.handle})`],
    ["Role", (m) => [m.admin ? "Server admin" : m.agent ? "Agent" : "Member", m.disabled ? "switched off" : ""].filter(Boolean).join(", ")],
    ["Can use", (m) => accessWords(m.areas)],
    ["Change", (m) => (m.admin || m.agent ? "" : el("button", { class: "quiet", "aria-label": `Change what ${m.name || m.handle} can use`, onclick: () => changeAccess(m) }, "Change"))],
  ], people, "Nobody by that name."));
}
function peopleError(err) {
  $("admin-result").className = "error";
  $("admin-result").textContent = `People couldn't be read: ${err.message}`;
}
$("people-search").addEventListener("submit", (e) => { e.preventDefault(); findPeople().catch(peopleError); });

async function changeAccess(m) {
  const who = m.name || m.handle;
  const d = $("access");
  $("access-title").textContent = `What can ${who} use?`;
  const read = accessForm($("access-choice"), "Access", m.areas);
  d.returnValue = "no";
  d.showModal();
  await new Promise((ok) => { d.addEventListener("close", ok, { once: true }); });
  if (d.returnValue !== "yes" || !session) return;
  const out = $("admin-result");
  const areas = read();
  out.className = areas === undefined ? "error" : "";
  out.textContent = areas === undefined ? "Choose at least one area. Nothing was changed." : "Working…";
  if (areas === undefined) return;
  const path = `/v1/admin/members/${encodeURIComponent(m.id)}/access`;
  try {
    let r;
    try {
      r = await api("PUT", path, { areas });
    } catch (err) {
      if (err.code !== "in_other_spaces") throw err;
      const { spaces, can_leave: can } = err.body;
      const name = (s) => s.name ?? "a private workspace";
      const stuck = spaces.filter((s) => s.blocked);
      if (!can) {
        const why = stuck.map((s) => `${name(s)} (${s.blocked === "only_owner" ? "they are its only owner: someone else has to become one" : "it is shared with another company: take them out there"})`).join("; ");
        throw new Error(`${who} can't be taken out of ${why}. Nothing was changed.`);
      }
      if (!(await ask(`Take ${who} out of ${spaces.length === 1 ? "1 workspace" : `${num(spaces.length)} workspaces`}?`,
        `${spaces.map(name).join(", ")}. Their devices delete what they kept from there. Giving back access later doesn't put them back in.`, "Take out and limit"))) {
        out.textContent = "Not changed.";
        return;
      }
      r = await api("PUT", path, { areas, leave: true });
    }
    out.textContent = r.areas ? `${who} can now use: ${accessWords(r.areas)}.` : `${who} can use everything again. Add them to the workspaces they need.`;
    await findPeople();
    refresh();
  } catch (err) {
    out.className = "error";
    out.textContent = `That didn't work: ${err.message}`;
  }
}

// #people/<id>, from the admin app: that person's access.
async function openLinked() {
  const id = location.hash.startsWith("#people/") ? decodeURIComponent(location.hash.slice(8)) : "";
  if (!id || !session || !choices) return;
  history.replaceState(null, "", location.pathname + location.search);
  $("people").scrollIntoView();
  const m = (await api("GET", `/v1/admin/members?id=${encodeURIComponent(id)}`)).members[0];
  if (m && !m.admin && !m.agent) changeAccess(m);
}

$("make-invite").addEventListener("click", (e) => act(e.target, "Create an invite?",
  "Whoever has the code can make one account on this server within 7 days.", "Create", async () => {
    const areas = inviteAreas();
    if (areas === undefined) throw new Error("choose at least one area");
    const r = await api("POST", "/v1/admin/invites", { areas });
    $("invite-code").value = r.code;
    $("invite-out").hidden = false;
    $("invite-code").select();
    return `Invite made. It works once, within ${r.expires_in_days} days${r.areas ? `, for: ${accessWords(r.areas)}` : ""}.`;
  }));

$("fed-sync").addEventListener("click", (e) => act(e.target, "Sync with partners now?",
  "The server sends what is waiting and fetches what is new. Nothing is lost if a partner is away.", "Sync", async () => {
    const r = await api("POST", "/v1/admin/federation/sync");
    const failed = new Set((r.errors || []).map((x) => x.link)).size;
    return failed ? `The sync ran, but ${failed === 1 ? "1 partner link" : `${num(failed)} partner links`} failed. See Federation above.` : "Synced with partners.";
  }));

// The version, whether there's a newer one and how to update, and whether
// the server can restart itself (only where a service manager starts it
// again; elsewhere the button is off and says how).
let upkeep = null;
function showUpkeep(u) {
  upkeep = u;
  const up = u.update || {};
  const parts = [`This server runs Blastfurnace ${u.version}.`];
  if (up.newer) parts.push(`Version ${up.latest} is out. To update:`);
  else if (up.latest) parts.push(`That's the latest (looked ${ago(up.checked_at)}).`);
  else if (!up.check_on) parts.push("It doesn't look for new versions by itself (see Look for new versions in Settings).");
  if (!u.restart?.possible) parts.push(`Restarting from here is off, because nothing would start the server again. Restart it where it runs: ${u.restart?.by_hand || ""}.`);
  $("upkeep-text").textContent = parts.join(" ");
  const steps = up.newer ? up.steps || [] : [];
  $("update-steps").replaceChildren(...steps.map((t) => el("li", {}, el("code", {}, t))),
    ...(up.url ? [el("li", {}, el("a", { href: up.url, rel: "noopener noreferrer", target: "_blank" }, "What's new in this release"))] : []));
  $("update-steps").hidden = !steps.length;
  $("restart").disabled = !u.restart?.possible;
}

$("update-check").addEventListener("click", (e) => act(e.target, "Look for a new version?",
  "The server asks GitHub for the latest Blastfurnace release. Nothing about this server is sent.", "Check", async () => {
    const u = await api("POST", "/v1/admin/update/check");
    showUpkeep(u);
    return u.update.newer ? `Version ${u.update.latest} is out. The steps are under Version and restart.` : `This is the latest version (${u.version}).`;
  }));

$("restart").addEventListener("click", (e) => act(e.target, "Restart the server?",
  `Everyone is disconnected for a few seconds while ${upkeep?.restart?.by || "the service manager"} starts it again. Settings that wait for a restart take effect. Nothing is lost.`, "Restart", async () => {
    await api("POST", "/v1/admin/restart", { confirm: true });
    return "Restarting. This page reconnects by itself.";
  }));

function showKeys(keys) {
  $("key-table").replaceChildren(table("Admin keys", [
    ["Name", (k) => k.name],
    ["Made", (k) => day(k.created_at)],
    ["Last used", (k) => (k.last_used ? ago(k.last_used) : "Never")],
    ["Revoke", (k) => el("button", { class: "quiet", "aria-label": `Revoke ${k.name}`, onclick: (e) => act(e.target, `Revoke “${k.name}”?`,
      "The program holding it loses access at once. This can't be undone; it would need a new key.", "Revoke", async () => {
        await api("DELETE", `/v1/admin/keys/${encodeURIComponent(k.id)}`);
        showKeys(await api("GET", "/v1/admin/keys"));
        return `Revoked “${k.name}”.`;
      }) }, "Revoke")],
  ], keys, "There are no admin keys."));
}

function showSettings(list) {
  const groups = new Map();
  for (const f of list) groups.set(f.group, [...(groups.get(f.group) || []), f]);
  const opened = new Set([...document.querySelectorAll("#settings details[open]")].map((x) => x.dataset.key));
  $("settings").replaceChildren(...[...groups].map(([g, fs]) =>
    el("details", { "data-key": g, open: opened.has(g) }, el("summary", {}, g), ...fs.map(settingForm))));
}

function settingForm(f) {
  const id = `set-${f.key}`;
  const help = [f.help, f.restart ? "Takes effect at the next start." : "", f.flag ? "Set on the command line, which wins over this." : ""].filter(Boolean).join(" ");
  const attrs = { id, "aria-describedby": help ? `${id}-help` : null, disabled: Boolean(f.flag) };
  let input;
  if (f.kind === "choice") {
    input = el("select", attrs, ...(f.options || []).map((o) => el("option", { value: o.value }, o.label)));
    input.value = f.value;
  } else if (f.kind === "bool") {
    input = el("input", { ...attrs, type: "checkbox" });
    input.checked = f.value === true;
  } else {
    input = el("input", { ...attrs, type: f.kind === "number" ? "number" : f.kind === "secret" ? "password" : "text", min: f.min, max: f.max, step: f.step, autocomplete: "off" });
    input.value = f.value ?? "";
  }
  const read = () => (f.kind === "bool" ? input.checked : f.kind === "number" ? (input.value === "" ? null : Number(input.value)) : input.value);
  const words = (v) => (f.kind === "secret" ? "a new value" : v === true ? "on" : v === false ? "off" : v == null || v === "" ? "empty"
    : `“${f.options?.find((o) => o.value === v)?.label ?? v}”`);
  const save = el("button", { class: "quiet", disabled: true, "aria-label": `Save ${f.label}` }, "Save");
  const atDefault = JSON.stringify(f.value ?? "") === JSON.stringify(f.default ?? "");
  const reset = atDefault || f.flag || !("default" in f) ? null : el("button", { type: "button", class: "quiet", "aria-label": `Restore the default of ${f.label}` }, "Restore default");
  reset?.addEventListener("click", () => act(reset, `Put “${f.label}” back to its default?`,
    `From ${words(f.value)} to ${words(f.default)}.${f.restart ? " It takes effect when the server next starts." : ""}`, "Restore", async () => {
      let r;
      try {
        r = await api("POST", "/v1/admin/settings/restore", { keys: [f.key] });
      } catch (err) {
        if (err.code !== "confirm_needed") throw err;
        const why = (err.warnings || []).map((w) => w.why).join(" ");
        if (!(await ask("Are you sure?", why, "Restore anyway"))) return "Not changed.";
        r = await api("POST", "/v1/admin/settings/restore", { keys: [f.key], confirm: true });
      }
      showSettings((await api("GET", "/v1/admin/settings")).settings);
      return `“${f.label}” is back to its default.${r.restart_needed ? " Restart the server to use it." : ""}`;
    }));
  input.addEventListener("input", () => { save.disabled = read() === (f.value ?? (f.kind === "number" ? null : "")); });
  return el("form", {
    onsubmit: (e) => {
      e.preventDefault();
      const v = read();
      const off = f.key === "dashboard_page" && v === false ? " This page stops working at once, for every admin. An app or the API can turn it on again." : "";
      const why = f.confirm?.[String(v)] ? ` ${f.confirm[String(v)]}` : "";
      act(save, `Change “${f.label}”?`, `From ${words(f.value)} to ${words(v)}.${f.restart ? " It takes effect when the server next starts." : ""}${off}${why}`, "Change", async () => {
        const r = await api("PUT", "/v1/admin/settings", { values: { [f.key]: v } });
        showSettings((await api("GET", "/v1/admin/settings")).settings);
        return `Changed “${f.label}”.${r.restart_needed ? " Restart the server to use it." : ""}`;
      });
    },
  }, el("label", { for: id }, f.label), el("div", { class: "control" }, input, save, reset), help ? el("p", { class: "muted small", id: `${id}-help` }, help) : null);
}

// --- start ---------------------------------------------------------------------------------------

async function start() {
  // An app's link: exchange its code, and take it out of the address first.
  const code = location.hash.startsWith("#link=") ? location.hash.slice(6) : "";
  if (code) {
    history.replaceState(null, "", location.pathname + location.search);
    try {
      const r = await api("POST", "/v1/dashboard/session", { code }, null);
      sessionStorage.setItem(LINK_KEY, r.token);
      return open({ token: r.token, readOnly: true });
    } catch (err) {
      if (err.status === 401) return linkEnded();
      return showMessage("The dashboard couldn't open", "The server didn't answer. Open the dashboard again from your app.");
    }
  }
  // The same view after a reload, in this tab only.
  const link = sessionStorage.getItem(LINK_KEY);
  if (link) return open({ token: link, readOnly: true });
  const s = await Device.session();
  if (s) open({ token: s.token, readOnly: false }); else showSignIn();
}
addEventListener("hashchange", () => { if (location.hash.startsWith("#link=")) start(); else openLinked().catch(peopleError); });
start();
