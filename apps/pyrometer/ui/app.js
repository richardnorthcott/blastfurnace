// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

import { $, UNKNOWN, ago, ask, bytes, clock, day, el, facts, num, plural, sign, span, state, table, when } from "./kit.js";
import { charts, strip } from "./charts.js";
import { call, inApp, on, sampling, setSampling } from "./bridge.js";

let list = [];
let at = { page: "all" }; // or {page: "server", id, tab}
let running = {}; // server id: the checks finished so far

const TABS = [["overview", "Overview"], ["tests", "Tests"], ["logs", "Log"], ["settings", "Settings"]];
const URGENT = ["down", "critical", "key", "warn", "unknown", "ok"];
const byUrgency = (a, b) => URGENT.indexOf(a.state) - URGENT.indexOf(b.state) || a.name.localeCompare(b.name);
const one = (id) => list.find((s) => s.id === id);
const host = (s) => new URL(s.url).host;
const waiting = (s) => s.doc.queues.reduce((n, q) => n + (q.waiting || 0), 0);

// --- versions ----------------------------------------------------------------

function newer(a, b) {
  const [x, y] = [a, b].map((v) => v.split(/[.-]/).map((n) => parseInt(n, 10) || 0));
  for (let i = 0; i < 3; i++) if ((x[i] || 0) !== (y[i] || 0)) return (x[i] || 0) > (y[i] || 0);
  return false;
}
const version = (s) => s.doc?.server?.version;
// The newest version any server runs or has heard of.
const newest = () => list.flatMap((s) => [version(s), s.upkeep?.update?.latest]).filter(Boolean).reduce((a, b) => (a && !newer(b, a) ? a : b), null);
const behind = (s) => version(s) && newer(newest(), version(s));
const versionWords = (s) => (behind(s) ? `${version(s)} (${newest()} is out)` : version(s) || UNKNOWN);

// --- the frame ----------------------------------------------------------------

function go(to) {
  at = to;
  draw();
  $("main").scrollTop = 0;
  $("main").focus({ preventScroll: true });
}
const open = (id, tab = "overview") => go({ page: "server", id, tab });

function side() {
  const here = (yes) => (yes ? "page" : null);
  const focused = document.activeElement?.dataset?.server;
  $("nav-all").toggleAttribute("aria-current", false);
  if (at.page === "all") $("nav-all").setAttribute("aria-current", "page");
  $("nav-all").hidden = !list.length;
  $("nav-add").hidden = sampling || !list.length;
  $("sample-note").hidden = !sampling;
  $("leave-samples").hidden = !inApp;
  $("nav-list").replaceChildren(...list.map((s) => el("button", { class: "nav", "data-server": s.id, "aria-current": here(at.id === s.id), onclick: () => open(s.id) },
    sign(s.state), el("span", { class: "name" }, s.name), s.ms != null && !s.fault ? el("span", { class: "ms" }, `${s.ms} ms`) : null)));
  if (focused) document.querySelector(`[data-server="${CSS.escape(focused)}"]`)?.focus();
}

function draw() {
  if (at.page === "server" && !one(at.id)) at = { page: "all" };
  side();
  const page = !list.length ? welcome() : at.page === "all" ? fleet() : server(one(at.id));
  $("main").replaceChildren(page);
}

async function load() {
  list = await call("servers");
  // Forms and the log are left alone while someone uses them, and a chart
  // isn't pulled away from under the pointer.
  if (list.length && at.page === "server" && at.tab !== "overview" && one(at.id)) {
    side();
    head(one(at.id));
  } else if ($("tip").hidden) {
    const keep = $("main").scrollTop;
    draw();
    $("main").scrollTop = keep;
  } else side();
}

// --- no servers yet ---------------------------------------------------------------

function welcome() {
  return el("section", { class: "welcome" },
    el("img", { src: "icon.svg", alt: "", width: 132, height: 132 }),
    el("h1", {}, "Watch your Blastfurnace servers"),
    el("p", { class: "muted" }, "See every server's health in one place, hear about trouble while this window is closed, and test a server whenever you want to be sure."),
    el("div", { class: "row" }, el("button", { onclick: addServer }, "Add a server"), el("button", { class: "quiet", onclick: () => sample(true) }, "Look around with samples")));
}

async function sample(on) {
  setSampling(on);
  at = { page: "all" };
  running = {};
  await load();
}

const KEY_HELP = () => el("p", { class: "muted small" }, "Make a key on the server's computer: ", el("code", {}, "blastfurnace-server admin-key --name Pyrometer"),
  ". Add ", el("code", {}, "--data"), " with the data folder if yours isn't the usual one. The key is kept in this computer's secure store.");
const field = (label, attrs) => el("label", {}, label, el("input", { autocomplete: "off", autocapitalize: "none", spellcheck: "false", required: true, ...attrs }));

async function addServer() {
  let id;
  await ask({
    title: "Add a server", yes: "Add",
    body: [field("Address", { name: "address", placeholder: "https://blastfurnace.example" }), field("Admin key", { name: "key", type: "password", placeholder: "bfadm_…" }), KEY_HELP()],
    send: async (f) => { id = await call("add_server", { address: f.get("address"), key: f.get("key") }); },
  });
  if (id) { await load(); open(id); }
}

// --- all servers --------------------------------------------------------------------

function verdict() {
  const n = (...k) => list.filter((s) => k.includes(s.state)).length;
  const bad = n("down", "critical"), warn = n("warn", "key");
  if (bad) return state("critical", `${plural(bad, "server")} in trouble`);
  if (warn) return state("warn", `${plural(warn, "server needs", "servers need")} attention`);
  return n("ok") === list.length ? state("ok") : state("unknown");
}

function fleet() {
  const sorted = [...list].sort(byUrgency);
  return el("div", { class: "stack" },
    el("header", { class: "row between" }, el("h1", {}, "All servers"), el("div", { class: "row" }, verdict(),
      el("button", { class: "quiet", onclick: testAll, disabled: Object.keys(running).length > 0 }, Object.keys(running).length ? "Testing…" : "Test all"))),
    el("div", { class: "fleet" }, sorted.map(card)),
    list.length > 1 ? el("section", { class: "card" }, el("h2", {}, "Side by side"), compare(sorted)) : null);
}

function card(s) {
  const d = s.doc;
  const alerts = (d?.alerts || []).filter((a) => a.level !== "ok");
  const tests = s.report && tally(s.report.checks);
  return el("article", { class: "card server" },
    el("div", { class: "row between" }, el("h3", {}, el("button", { onclick: () => open(s.id) }, s.name)), state(s.state)),
    s.fault ? el("p", { class: "error" }, s.fault) : null,
    d ? el("dl", { class: "trio" },
      trio("People today", num(d.counts.people.active_24h)), trio("Events today", num(d.events.last_24h)), trio("Free disk", bytes(d.storage.disk_free_bytes))) : null,
    strip(s),
    d && !s.fault ? el("ul", { class: "worst" }, alerts.slice(0, 2).map((a) => el("li", {}, sign(a.level), el("span", {}, a.message))),
      alerts.length > 2 ? el("li", { class: "muted" }, `and ${alerts.length - 2} more`) : null) : null,
    tests ? el("p", { class: "small muted" }, `Tested ${ago(s.report.at)}: ${tests.words}`) : null);
}
const trio = (k, v) => el("div", {}, el("dt", {}, k), el("dd", {}, v));

function compare(rows) {
  const has = (f) => (s) => (s.doc ? f(s) : UNKNOWN);
  return table("Servers side by side", [
    ["Server", (s) => s.name],
    ["Version", (s) => (behind(s) ? el("span", {}, `${version(s)} `, el("span", { class: "state warn" }, `${newest()} is out`)) : version(s) || UNKNOWN)],
    ["Up for", has((s) => span(s.doc.server.uptime_seconds)), true],
    ["Answer time", (s) => (s.ms == null ? UNKNOWN : `${s.ms} ms`), true],
    ["People", has((s) => num(s.doc.counts.people.total)), true],
    ["Data", has((s) => bytes(s.doc.storage.data_bytes)), true],
    ["Free disk", has((s) => bytes(s.doc.storage.disk_free_bytes)), true],
    ["Waiting to go out", has((s) => num(waiting(s))), true],
  ], rows, "");
}

// --- one server --------------------------------------------------------------------------

function head(s) {
  const e = el("header", { id: "head", class: "row between" },
    el("div", {}, el("h1", {}, s.name), el("p", { class: "muted" }, `${host(s)} · ${s.ok_at ? `heard from ${ago(s.ok_at)}` : "not heard from yet"}`)),
    state(s.state));
  $("head")?.replaceWith(e);
  return e;
}

function server(s) {
  const body = { overview, tests, logs, settings }[at.tab];
  return el("div", { class: "stack" }, head(s),
    el("div", { class: "tabs", role: "tablist", "aria-label": s.name, onkeydown: arrows }, TABS.map(([id, label]) =>
      el("button", { role: "tab", id: `tab-${id}`, "aria-selected": String(id === at.tab), "aria-controls": "panel", tabindex: id === at.tab ? 0 : -1, onclick: () => { at.tab = id; draw(); $(`tab-${id}`).focus(); } }, label))),
    el("div", { id: "panel", class: "stack", role: "tabpanel", "aria-labelledby": `tab-${at.tab}` }, body(s)));
}
function arrows(e) {
  const step = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
  if (!step) return;
  const i = TABS.findIndex(([id]) => id === at.tab);
  $(`tab-${TABS[(i + step + TABS.length) % TABS.length][0]}`).click();
}

const tile = (label, big, small) => el("div", { class: "card" }, el("dt", {}, label), el("dd", { class: "big" }, big), el("dd", { class: "muted small" }, small));
// An ISO code gets its sign; anything else is shown as the server gave it.
function amount({ amount: n, currency }) {
  try { return n.toLocaleString([], { style: "currency", currency }); } catch { return `${n.toFixed(2)} ${currency}`; }
}
const money = (l) => l.map(amount).join(" + ") || "None";
const KEY_PLACES = { data: "In the data folder", env: "Given at start", file: "In a file elsewhere", keychain: "Keychain", systemd: "systemd credential", "aws-kms": "AWS key service", "gcp-kms": "Google key service", "azure-kms": "Azure key service" };

function overview(s) {
  const d = s.doc;
  const out = [];
  if (s.fault) {
    out.push(el("div", { class: `notice ${s.state === "key" ? "" : "critical"}`, role: "alert" }, `${s.fault}.`, d ? ` What you see is from ${clock(s.ok_at)}.` : "",
      s.state === "key" ? el("div", {}, el("button", { class: "quiet", onclick: () => replaceKey(s) }, "Give it a new key")) : null));
  }
  if (!d) return out.length ? out : [el("p", { class: "muted" }, "Asking the server…")];
  const opened = new Set([...document.querySelectorAll(".chart details[open]")].map((x) => x.dataset.key));
  const on = (p) => (p == null ? UNKNOWN : p.on ? "On" : p.wanted ? "Couldn't start" : "Off");
  const b = d.storage.backup;
  out.push(
    el("ul", { class: "alerts", "aria-label": "Alerts" }, d.alerts.map((a) => el("li", { class: "card" }, sign(a.level), el("span", {}, a.message)))),
    s.upkeep?.update.newer ? el("div", { class: "card row between" }, el("span", {}, `Version ${s.upkeep.update.latest} of Blastfurnace is out. This server runs ${s.upkeep.version}.`),
      el("button", { class: "quiet", onclick: () => open(s.id, "settings") }, "How to update")) : null,
    el("section", { class: "card" }, strip(s)),
    el("dl", { class: "tiles" },
      tile("People today", num(d.counts.people.active_24h), `of ${num(d.counts.people.total)}`),
      tile("Agents today", num(d.counts.agents.active_24h), `of ${num(d.counts.agents.total)}`),
      tile("Events today", num(d.events.last_24h), `${num(d.events.last_hour)} in the last hour`),
      tile("Agent runs now", num(d.runs.running), `${num(d.runs.failed_24h)} failed today`),
      tile("AI this month", money(d.ai.spend), "by the server's records")),
    s.history ? el("section", {}, el("h2", {}, "Last 7 days"), el("div", { class: "charts" }, charts(s.history, d.at, opened))) : null,
    el("div", { class: "columns" },
      el("section", { class: "card" }, el("h2", {}, "Server"), facts([
        ["Version", versionWords(s)], ["Up for", span(d.server.uptime_seconds)], ["Memory, at most", bytes(d.server.memory_peak_bytes)],
        ["Tailscale", on(d.network.tailscale)], ["Problems logged", `${num(d.problems.errors_1h)} errors, ${num(d.problems.warnings_1h)} warnings in the last hour`],
        ["Audit log", d.audit.intact ? `Intact, ${num(d.audit.entries)} entries` : "Altered"],
        ...d.network.certificates.map((c) => ["Certificate", c.expires_at ? `${c.name}, until ${day(c.expires_at)}` : `${c.name}, end not known`])])),
      el("section", { class: "card" }, el("h2", {}, "Storage"), facts([
        ["All data", bytes(d.storage.data_bytes)], ["Database", bytes(d.storage.database_bytes)], ["Free disk", bytes(d.storage.disk_free_bytes)],
        d.storage.key ? ["Database key", KEY_PLACES[d.storage.key.place] || d.storage.key.place] : null,
        b ? ["Last backup", b.made_at ? ago(b.made_at) : "None made here"] : null, b?.made_at ? ["Last checked", b.checked_at ? ago(b.checked_at) : "Never"] : null]))),
    el("section", { class: "card" }, el("h2", {}, "Queues"), table("Queues", [
      ["Queue", (q) => q.label], ["Waiting", (q) => num(q.waiting), true], ["Failed today", (q) => num(q.failed_24h), true],
      ["Longest wait", (q) => (q.oldest_at ? span((d.at - q.oldest_at) / 1000) : "None"), true],
    ], d.queues.filter((q) => q.waiting != null), "No queues.")),
    d.connectors.items.length ? el("section", { class: "card" }, el("h2", {}, "Connectors"), table("Connectors", [
      ["Name", (x) => x.name], ["Kind", (x) => x.label], ["State", (x) => state(x.state, x.state === "ok" ? "OK" : null)], ["Problem", (x) => x.error?.message || "None"],
    ], d.connectors.items, "")) : null,
    d.federation.peers.length ? el("section", { class: "card" }, el("h2", {}, "Federation"), table("Federation", [
      ["Server", (p) => p.domain], ["State", (p) => state(p.state, p.state === "ok" ? "OK" : null)], ["Workspaces", (p) => num(p.spaces), true], ["Last fetched", (p) => ago(p.last_sync_at)],
    ], d.federation.peers, "")) : null);
  return out;
}

// --- tests ------------------------------------------------------------------------------------

function tally(checks) {
  const n = (k) => checks.filter((c) => c.outcome === k).length;
  const [pass, warn, fail, skip] = ["pass", "warn", "fail", "skip"].map(n);
  const words = [fail && `${fail} failed`, warn && plural(warn, "warning"), `${pass} passed`, skip && `${skip} not run`].filter(Boolean).join(", ");
  return { fail, warn, words, key: fail ? "fail" : warn ? "warn" : "pass", title: fail ? "Something is wrong" : warn ? "Working, with warnings" : "Everything works" };
}

function tests(s) {
  const live = running[s.id];
  const checks = live || s.report?.checks || [];
  const t = !live && s.report && tally(checks);
  const groups = [...new Set(checks.map((c) => c.group))];
  return [
    el("section", { class: "card verdict" },
      live ? el("div", { role: "status" }, el("strong", {}, "Testing…"), el("p", { class: "muted" }, checks.at(-1)?.label || "Finding the address"))
        : t ? el("div", { role: "status" }, el("strong", {}, sign(t.key), ` ${t.title}`), el("p", { class: "muted" }, `${t.words}. ${when(s.report.at)}, in ${(s.report.took_ms / 1000).toFixed(1)} s.`))
          : el("div", {}, el("strong", {}, "Not tested yet"), el("p", { class: "muted" }, "Takes a few seconds and changes nothing on the server.")),
      el("div", { class: "row" }, t ? el("button", { class: "quiet", onclick: () => copyReport(s) }, "Copy report") : null,
        el("button", { disabled: Boolean(live), onclick: () => runTests(s.id) }, t ? "Test again" : "Run the tests"))),
    ...groups.map((g) => el("section", { class: "card" }, el("h2", {}, g), el("ul", { class: "checks" }, checks.filter((c) => c.group === g).map((c) =>
      el("li", {}, sign(c.outcome), el("span", {}, c.label), el("span", { class: "value" }, c.value), c.detail ? el("span", { class: "detail" }, c.detail) : null))))),
    messageCard(s),
  ];
}

function messageCard(s) {
  const box = el("section", { class: "card stack" }, el("div", {}, el("h2", {}, "Message test"),
    el("p", { class: "muted" }, "Writes a reply in a thread of its own and reads it back. It needs an integration token that may post, comment and read in one workspace: make one in Smithy, in Settings, Integrations.")));
  const buttons = el("div", { class: "row" });
  box.append(buttons);
  call("has_test_token", { id: s.id }).then((has) => {
    buttons.append(el("button", { class: "quiet", onclick: () => ask({
      title: "Set up the message test", yes: "Save", body: [field("Integration token", { name: "token", type: "password", placeholder: "bfit_…" })],
      send: (f) => call("set_test_token", { id: s.id, token: f.get("token") }),
    }).then((ok) => ok && draw()) }, has ? "Change the token" : "Set up"));
    if (has) buttons.append(el("button", { class: "quiet", onclick: async (e) => { try { await call("set_test_token", { id: s.id, token: null }); draw(); } catch (x) { e.target.after(el("span", { class: "error" }, String(x.message || x))); } } }, "Turn off"));
  }).catch((x) => buttons.append(el("p", { class: "error" }, String(x.message || x))));
  return box;
}

async function runTests(id) {
  running[id] = [];
  draw();
  try { await call("run_tests", { id }); } catch (x) {
    delete running[id];
    await ask({ title: "The tests couldn't run", body: [el("p", {}, String(x.message || x))], yes: "OK", no: null });
  }
  delete running[id];
  list = await call("servers");
  if (at.page === "all" || (at.id === id && at.tab === "tests")) draw(); else side();
}
async function testAll() {
  const jobs = list.map((s) => runTests(s.id));
  await Promise.all(jobs);
}

function reportText(s) {
  const mark = { pass: "ok  ", warn: "WARN", fail: "FAIL", skip: "-   " };
  const r = s.report;
  return [`${s.name} (${host(s)}), tested ${new Date(r.at).toISOString()} by Pyrometer`, tally(r.checks).words, "",
    ...r.checks.flatMap((c) => [`${mark[c.outcome]}  ${c.group}: ${c.label}${c.value ? `: ${c.value}` : ""}`, ...(c.detail ? [`      ${c.detail}`] : [])])].join("\n");
}
async function copyReport(s) {
  const text = reportText(s);
  let copied = true;
  try { await navigator.clipboard.writeText(text); } catch { copied = false; }
  ask({ title: copied ? "Copied" : "Test report", body: [el("pre", { class: "log" }, text)], yes: "OK", no: null });
}

// --- log -----------------------------------------------------------------------------------------

function logs(s) {
  const box = el("section", { class: "card" });
  const pick = el("select", { "aria-label": "Show", onchange: () => fill() }, [["info", "Everything"], ["warn", "Warnings and errors"], ["error", "Errors"]].map(([v, t]) => el("option", { value: v }, t)));
  async function fill() {
    try {
      const l = await call("logs", { id: s.id, level: pick.value });
      const t = table("Server log", [
        ["When", (x) => el("span", { class: "at" }, when(x.at))],
        ["Level", (x) => state({ error: "critical", warn: "warn" }[x.level] || "info", { error: "Error", warn: "Warning" }[x.level] || "Info")],
        ["Part", (x) => el("span", { class: "at" }, x.target)], ["Message", (x) => x.message]], [...l].reverse(), "Nothing at this level since the server started.");
      t.classList.add("log");
      box.replaceChildren(t);
    } catch (x) { box.replaceChildren(el("p", { class: "error" }, String(x.message || x))); }
  }
  fill();
  return [el("div", { class: "row between" }, el("p", { class: "muted" }, "The latest 300 lines, newest first. Kept by the server since it started."),
    el("div", { class: "control" }, pick, el("button", { class: "quiet", onclick: fill }, "Refresh"))), box];
}

// --- settings ---------------------------------------------------------------------------------------

function settings(s) {
  const box = el("section", { class: "card", id: "settings" }, el("p", { class: "muted" }, "Asking the server…"));
  const out = el("p", { role: "status" });
  const fill = async () => {
    try {
      const { settings: fs } = await call("settings", { id: s.id });
      const opened = new Set([...box.querySelectorAll("details[open]")].map((x) => x.dataset.key));
      const groups = [...new Set(fs.map((f) => f.group))];
      box.replaceChildren(...groups.map((g) => el("details", { "data-key": g, open: opened.has(g) }, el("summary", {}, g), fs.filter((f) => f.group === g).map((f) => settingForm(s, f, out, fill)))));
    } catch (x) { box.replaceChildren(el("p", { class: "error" }, String(x.message || x))); }
  };
  fill();
  return [
    el("section", { class: "card stack" }, el("h2", {}, "In Pyrometer"),
      el("label", { class: "control" }, (() => {
        const c = el("input", { type: "checkbox", onchange: () => call("set_muted", { id: s.id, muted: !c.checked }) });
        c.checked = !s.muted;
        return c;
      })(), "Notify me about this server"),
      el("div", { class: "row" },
        el("button", { class: "quiet", onclick: () => call("open_dashboard", { id: s.id }).catch((x) => { out.className = "error"; out.textContent = String(x.message || x); }) }, "Open its dashboard page"),
        el("button", { class: "quiet", onclick: () => replaceKey(s) }, "Replace the key"),
        el("button", { class: "quiet", onclick: () => removeServer(s) }, "Remove from the list"))),
    s.upkeep ? upkeepCard(s) : null, out, el("h2", {}, "On the server"), box];
}

// Restarting is for a person signed in with their password, which this app
// neither has nor wants: the server's own page does it.
function upkeepCard(s) {
  const box = el("section", { class: "card stack" });
  const out = el("p", { role: "status" });
  const fill = (u) => {
    const up = u.update, r = u.restart;
    const news = up.newer ? `Version ${up.latest} is out. This server runs ${u.version}. To update, on the server's computer:`
      : up.latest ? `This server runs ${u.version}, the latest version (checked ${ago(up.checked_at)}).`
        : `This server runs ${u.version}. It hasn't looked for a newer one.`;
    box.replaceChildren(...[el("h2", {}, "Version and restart"), el("p", {}, news),
      up.newer ? el("ol", { class: "steps" }, up.steps.map((t) => el("li", {}, el("code", {}, t)))) : null,
      r.possible ? null : el("p", { class: "muted" }, `${r.why} To restart it by hand: ${r.by_hand}`),
      el("div", { class: "row" },
        r.possible ? el("button", { onclick: () => restart(s, out) }, "Restart the server") : null,
        el("button", { class: "quiet", onclick: async (e) => {
          e.target.disabled = true;
          out.className = "";
          out.textContent = "The server is asking GitHub…";
          try { const n = await call("check_update", { id: s.id }); out.textContent = n.update.newer ? "" : "No newer version."; fill(n); } catch (x) { out.className = "error"; out.textContent = String(x.message || x); e.target.disabled = false; }
        } }, "Check for a new version"),
        up.newer && up.url ? el("button", { class: "quiet", onclick: () => call("open_release", { id: s.id }).catch((x) => { out.className = "error"; out.textContent = String(x.message || x); }) }, "What is new") : null), out].filter(Boolean));
  };
  fill(s.upkeep);
  return box;
}
async function restart(s, out) {
  const ok = await ask({ title: `Restart ${s.name}?`, yes: "Open its dashboard",
    body: [el("p", {}, "Restarting needs your own sign-in and password. Its dashboard page opens in your browser: sign in there and press Restart server."), el("p", { class: "muted" }, "Everyone is disconnected for a few seconds. Nothing is lost.")],
    send: () => call("open_dashboard", { id: s.id }) });
  if (ok) { out.className = ""; out.textContent = "Its dashboard page is open in your browser."; }
}

function replaceKey(s) {
  return ask({ title: `New key for ${s.name}`, yes: "Replace", body: [field("Admin key", { name: "key", type: "password", placeholder: "bfadm_…" }), KEY_HELP()], send: (f) => call("replace_key", { id: s.id, key: f.get("key") }) });
}
async function removeServer(s) {
  const ok = await ask({ title: `Remove ${s.name} from the list?`, yes: "Remove", body: [el("p", {}, "Pyrometer forgets the server and its key. Nothing changes on the server, where the key keeps working until you revoke it on its dashboard page.")], send: () => call("remove_server", { id: s.id }) });
  if (ok) { at = { page: "all" }; load(); }
}

async function restoreDefault(s, f, to, out, again) {
  let r;
  const send = (confirm) => async () => { r = await call("restore_setting", { id: s.id, key: f.key, confirm }); };
  let ok = await ask({ title: `Restore the default of “${f.label}”?`, yes: "Restore", body: [el("p", {}, `It goes back to ${to} on ${s.name}.${f.restart ? " It takes effect when the server next starts." : ""}`)], send: send(false) });
  if (ok && r.confirm) {
    ok = await ask({ title: "This may cut you off", yes: "Restore anyway", body: r.confirm.map((w) => el("p", {}, w.why)), send: send(true) });
  }
  if (!ok) return;
  out.className = "";
  out.textContent = `“${f.label}” is back to its default.${r.restart_needed ? " Restart the server to use it." : ""}`;
  again();
}

function settingForm(s, f, out, again) {
  const id = `set-${f.key}`;
  const help = [f.help, f.restart ? "Takes effect at the next start." : "", f.flag ? "Set on the command line, which wins over this." : ""].filter(Boolean).join(" ");
  const attrs = { id, "aria-describedby": help ? `${id}-help` : null, disabled: Boolean(f.flag) };
  let input;
  if (f.kind === "choice") {
    input = el("select", attrs, (f.options || []).map((o) => el("option", { value: o.value }, o.label)));
    input.value = f.value;
  } else if (f.kind === "bool") {
    input = el("input", { ...attrs, type: "checkbox" });
    input.checked = f.value === true;
  } else {
    input = el("input", { ...attrs, type: f.kind === "number" ? "number" : f.kind === "secret" ? "password" : "text", min: f.min, max: f.max, step: f.step, autocomplete: "off" });
    input.value = f.value ?? "";
  }
  const read = () => (f.kind === "bool" ? input.checked : f.kind === "number" ? (input.value === "" ? null : Number(input.value)) : input.value);
  const words = (v) => (f.kind === "secret" ? "a new value" : v === true ? "on" : v === false ? "off" : v == null || v === "" ? "empty" : `“${f.options?.find((o) => o.value === v)?.label ?? v}”`);
  const save = el("button", { class: "quiet", disabled: true, "aria-label": `Save ${f.label}` }, "Save");
  input.addEventListener("input", () => { save.disabled = read() === (f.value ?? (f.kind === "number" ? null : "")); });
  const same = JSON.stringify(f.value ?? null) === JSON.stringify(f.default ?? null);
  const restore = s.upkeep && "default" in f && !f.flag && !same ? el("button", { type: "button", class: "quiet", "aria-label": `Restore the default of ${f.label}`, onclick: () => restoreDefault(s, f, f.kind === "secret" ? "empty" : words(f.default), out, again) }, "Restore default") : null;
  return el("form", {
    onsubmit: async (e) => {
      e.preventDefault();
      let r;
      const ok = await ask({ title: `Change “${f.label}” on ${s.name}?`, yes: "Change", body: [el("p", {}, `From ${words(f.value)} to ${words(read())}.${f.restart ? " It takes effect when the server next starts." : ""}`)],
        send: async () => { r = await call("set_setting", { id: s.id, key: f.key, value: read() }); } });
      if (!ok) return;
      out.className = "";
      out.textContent = `Changed “${f.label}”.${r?.restart_needed ? " Restart the server to use it." : ""}`;
      again();
    },
  }, el("label", { for: id }, f.label), el("div", { class: "control" }, input, save, restore), help ? el("p", { class: "muted small", id: `${id}-help` }, help) : null);
}

// --- start --------------------------------------------------------------------------------------------

$("nav-all").onclick = () => go({ page: "all" });
$("nav-add").onclick = addServer;
$("leave-samples").onclick = () => sample(false);
on("changed", load);
on("check", ({ server, check }) => {
  running[server]?.push(check);
  if (at.id === server && at.tab === "tests") draw();
});
let width = innerWidth;
addEventListener("resize", () => { if (innerWidth !== width) { width = innerWidth; if (at.page === "server" && at.tab === "overview") draw(); } });
load();
