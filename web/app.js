// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

// The Blastfurnace web client. It reads through /v1/view and sends events
// it signs itself (see bf.js). Text from the server is only ever set as
// text, or built into elements by text.js, never as HTML.
//
// Where you are is in the address: #needs, #all, #agents, #s/<space>,
// #p/<post>, #find/<words>. What you're writing lives outside #view, so
// news can redraw the page without touching it.

import { Device, secondFactor } from "/web/bf.js";
import { ago, el, markdown, plain, size, when } from "/web/text.js";
import { answerPermission, runView, startForm } from "/web/agents.js";

const $ = (id) => document.getElementById(id);
const enc = encodeURIComponent;
const EMOJI = ["👍", "🎉", "❤️", "👀", "🔥", "✅", "😄", "🙏"];

let session = null; // {token, account, device}
let state = fresh();
function fresh() {
  return {
    spaces: [], me: null, seq: 0, needs: [], lanes: null, detail: null, feed: null, members: new Map(),
    status: new Map(), people: null, writing: { mode: "post" }, files: [], drafts: new Map(), images: new Map(),
    told: null, turn: 0, feedMore: false, down: 0,
  };
}

// --- talking to the server ---------------------------------------------------

async function api(method, path, body, { raw, type } = {}) {
  const headers = {};
  if (session) headers.authorization = `Bearer ${session.token}`;
  if (body !== undefined) headers["content-type"] = type || "application/json";
  const r = await fetch(path, { method, headers, body: body === undefined ? undefined : type ? body : JSON.stringify(body) });
  if (r.status === 401 && session && path !== "/v1/login") {
    await signOut(false);
    throw new Error("You were signed out. Please sign in again.");
  }
  if (raw && r.ok) return r;
  const text = await r.text();
  let v;
  try { v = JSON.parse(text); } catch { v = { error: text }; }
  if (!r.ok) { const e = new Error(clean(v.error || r.statusText)); e.code = v.code; throw e; }
  return v;
}

// The server's errors start with a word for programs: "forbidden: …".
const clean = (m) => String(m).replace(/^(invalid|forbidden|conflict|not found): (?=.)/, "").replace(/^./, (c) => c.toUpperCase());

// Signs ops and sends them together, in order; throws at the first the
// server refuses.
async function sendMany(list) {
  if (!list.length) return [];
  const events = [];
  for (const { space, op } of list) events.push(await Device.sign(space, session.account.id, op));
  const r = await api("POST", "/v1/events", { events });
  for (const res of r.results || []) if (res.error) throw new Error(clean(res.error));
  return r.results || [];
}
const send = (space, op) => sendMany([{ space, op }]);
const sendAll = (answer) => sendMany(answer.sign || []);

function say(msg, bad) {
  $("status").textContent = msg || "";
  $("status").className = bad ? "bad" : "";
  clearTimeout(say.t);
  if (msg) say.t = setTimeout(() => say(""), bad ? 8000 : 2500);
}
const fail = (err) => { console.error(err); say(err.message || String(err), true); };

// Runs what a button does: once at a time, then shows what came of it.
async function go(button, f) {
  if (button) button.disabled = true;
  try { await f(); await refresh(button?.closest?.("[data-run]")); } catch (err) { fail(err); } finally { if (button) button.disabled = false; }
}
const app = { api, send, sendAll, person, open: (post) => to(`p/${post}`), go, fail, patchOf: (run) => patchOf(run) };

// --- small pieces --------------------------------------------------------------

function face(p) {
  const initials = (p.name || p.handle || "?").trim().split(/\s+/).map((w) => [...w][0]).slice(0, 2).join("").toUpperCase();
  const s = state.status.get(p.id);
  return el("span", { class: `face ${p.agent ? "agent" : ""}`, "aria-hidden": "true" },
    p.avatar ? el("img", { src: p.avatar.url, alt: "", loading: "lazy" }) : initials,
    s && !p.agent && s.presence !== "away" ? el("i", { class: s.presence }) : null);
}
function person(p) {
  const s = state.status.get(p.id);
  return el("span", { class: "person" }, face(p), el("strong", {}, p.name || p.handle),
    p.agent ? el("span", { class: "tag" }, "Agent") : null,
    s?.emoji || s?.text ? el("span", { class: "muted small", title: s.text }, s.emoji || "") : null);
}
const space = (id) => state.spaces.find((s) => s.id === id);
const spaceName = (s) => (s.kind === "dm" ? (s.people || []).filter((p) => p.id !== session.account.id).map((p) => p.name).join(", ") || s.name : s.name);
const words = (text) => el("div", { class: "words" }, ...markdown(text, { me: state.me?.handle.toLowerCase() }));
const empty = (text, ...more) => el("div", { class: "empty" }, el("p", {}, text), ...more);
const canWrite = (s) => s && s.role && s.role !== "guest" && !s.e2ee && !s.archived;

function reactions(target, list, spaceId) {
  const toggle = (emoji, on) => (e) => go(e.target, () => send(spaceId, { kind: "react", target, emoji, on }));
  const more = el("span", { class: "row picker", hidden: true }, EMOJI.filter((x) => !list.some((r) => r.emoji === x)).map((x) =>
    el("button", { class: "quiet small", "aria-label": `React with ${x}`, onclick: toggle(x, true) }, x)));
  return el("span", { class: "row reactions" },
    list.map((r) => el("button", { class: `quiet small ${r.mine ? "mine" : ""}`, "aria-pressed": String(!!r.mine), "aria-label": `${r.emoji}, ${r.count}`, onclick: toggle(r.emoji, !r.mine) }, `${r.emoji} ${r.count}`)),
    el("button", { class: "link small", onclick: () => { more.hidden = !more.hidden; } }, "React"), more);
}

// Pictures come with the bearer token, so each is fetched and kept as a blob.
const PICTURE = /^image\/(png|jpeg|gif|webp|avif)$/;
// Why opening a file could run code on the computer (blastfurnace-proto's
// runs_code, which every client follows), or null.
const CODE = [
  ["a program", "app exe com scr msi msix appx dll so dylib bin run elf out apk ipa jar class wasm"],
  ["a script", "sh bash zsh fish csh ksh command tool bat cmd ps1 psm1 vbs vbe js jse mjs cjs wsf wsh hta py pyw rb pl php lua applescript scpt scptd workflow action shortcut reg inf"],
  ["an installer or disk image", "pkg mpkg dmg iso img deb rpm appimage snap flatpak crx xpi vsix prefpane kext plugin mobileconfig terminal"],
  ["a shortcut", "lnk url webloc inetloc desktop library-ms searchconnector-ms settingcontent-ms scf"],
  ["a document with macros", "docm dotm xlsm xltm xlam pptm potm ppam ppsm sldm xll"],
  ["a web page", "html htm xhtml mht mhtml svg svgz xml xsl"],
];
function runsCode(f) {
  const ext = f.name.includes(".") ? f.name.split(".").pop().toLowerCase() : "";
  const hit = CODE.find(([, list]) => list.split(" ").includes(ext));
  if (hit) return hit[0];
  if (/html|xml|javascript|ecmascript|xsl|shockwave|x-mixed-replace/.test(f.mime)) return "a web page";
  if (/x-msdownload|x-executable|x-mach-binary|x-sh$|x-apple-diskimage|portable-executable/.test(f.mime)) return "a program";
  return null;
}

function fileView(f) {
  const risky = runsCode(f);
  const open = async () => {
    if (risky && !confirm(`${f.name} is ${risky}. Opening it can run code on your computer. Only save it if you trust who sent it and expected it.\n\nSave it anyway?`)) return;
    // The tab opens at once, or the browser would block it.
    try {
      const { url } = await api("POST", `/v1/files/${enc(f.id)}/url`, {});
      const a = el("a", { href: new URL(url, location.href).href, download: f.name, rel: "noopener" });
      document.body.append(a); a.click(); a.remove();
    } catch (err) { fail(err); }
  };
  const label = el("button", { class: `quiet small file${risky ? " risky" : ""}`, onclick: open, title: risky ? `${risky}: can run code when opened` : null },
    `${risky ? "⚠ " : ""}${f.name} · ${size(f.size)}${risky ? ` · ${risky}` : ""}`);
  if (!PICTURE.test(f.mime) || f.size > 12 << 20) return label;
  const img = el("img", { alt: f.name, class: "picture", width: f.width, height: f.height });
  (async () => {
    try {
      if (!state.images.has(f.id)) {
        state.images.set(f.id, (async () => URL.createObjectURL(new Blob([await (await api("GET", `/v1/files/${enc(f.id)}`, undefined, { raw: true })).arrayBuffer()], { type: f.mime })))());
      }
      img.src = await state.images.get(f.id);
    } catch { state.images.delete(f.id); img.replaceWith(label); }
  })();
  return el("figure", {}, img, el("figcaption", {}, label));
}
// The patch a run's node attached to its answer.
const patchOf = (run) => run.result_comment && (state.detail?.attachments || []).find((a) => a.target === run.result_comment && a.file.mime === "text/x-patch")?.file.id;
const filesOf = (target) => {
  const list = (state.detail.attachments || []).filter((a) => a.target === target);
  return list.length ? el("div", { class: "files" }, list.map((a) => fileView(a.file))) : null;
};

function cardView(card, comment) {
  // What an answer says is in its words; its card is for the machine.
  if (!card || card.kind === "acp_permission_answer") return null;
  const asks = card.kind === "acp_permission";
  const fields = (card.fields || []).filter((f) => !(asks && f.label === "Run"));
  if (asks && !waits(card, comment)) card = { ...card, actions: [] };
  const can = (card.actions || []).filter((a) => ["forge_action", "react", "run_permission"].includes(a.action));
  const other = (card.actions || []).length - can.length;
  return el("div", { class: "card inset" }, el("strong", {}, card.title),
    fields.length ? el("dl", {}, fields.flatMap((f) => [el("dt", {}, f.label), el("dd", {}, f.value)])) : null,
    can.length ? el("div", { class: "row" }, can.map((a) => el("button", {
      class: `small ${/^(allow|merge|approve)/.test(a.params?.kind || a.params?.do || "") ? "main" : "quiet"}`,
      onclick: (e) => go(e.target, () => cardAction(a, comment)),
    }, a.label))) : null,
    other > 0 ? el("p", { class: "muted small" }, "More can be done with this in the Mac and iPhone apps.") : null);
}

// Whether an agent still waits for the answer to this request: the last
// one its run made, while the run needs approval.
function waits(card, comment) {
  const of = (c) => (c?.fields || []).find((f) => f.label === "Run")?.value;
  const run = state.detail?.runs.find((r) => r.id === of(card));
  const last = state.detail?.comments.filter((c) => c.card?.kind === "acp_permission" && of(c.card) === run?.id)
    .reduce((a, b) => (!a || b.created_at >= a.created_at ? b : a), null);
  return run?.state === "needs_approval" && last?.id === comment?.id;
}

async function cardAction(a, comment) {
  const p = a.params || {};
  const d = state.detail;
  if (a.action === "run_permission") return answerPermission(app, d, comment, a);
  if (a.action === "react") return send(d.card.space, { kind: "react", target: comment ? comment.id : d.card.id, emoji: p.emoji || "👍", on: true });
  const body = { action: p.do };
  if (p.do === "comment") {
    body.body = await ask("Comment on the pull request", "Comment");
    if (!body.body) return;
  } else if (p.do === "label") {
    const t = await ask("Labels, separated by commas", "Labels");
    if (!t) return;
    body.labels = t.split(",").map((s) => s.trim()).filter(Boolean);
  } else if (["merge", "close"].includes(p.do) && !(await sure(`${a.label}: “${d.card.title}”?`, a.label))) return;
  await api("POST", `/v1/forge/${enc(p.post || d.card.id)}/action`, body);
}

// --- dialogs -------------------------------------------------------------------

function dialog(build) {
  const d = $("dialog");
  return new Promise((done) => {
    let answer = null;
    const close = (v) => { answer = v; d.close(); };
    d.replaceChildren(build(close));
    d.onclose = () => { d.replaceChildren(); done(answer); };
    d.showModal();
  });
}
const buttons = (close, label) => el("div", { class: "row end" }, el("button", { type: "button", class: "quiet", onclick: () => close(null) }, "Cancel"), el("button", { class: "main" }, label));
const sure = (question, label) => dialog((close) => el("form", { onsubmit: (e) => { e.preventDefault(); close(true); } }, el("p", {}, question), buttons(close, label)));
const ask = (title, label) => dialog((close) => {
  const t = el("textarea", { rows: 3, "aria-label": label, required: true });
  return el("form", { onsubmit: (e) => { e.preventDefault(); close(t.value.trim()); } }, el("h2", {}, title), t, buttons(close, "OK"));
});

async function people() {
  if (!state.people) {
    const d = await api("GET", "/v1/directory");
    // Admins who hid their account are in no list, except for other admins.
    const gone = d.hidden && !d.hidden.named ? d.hidden.accounts : [];
    state.people = d.accounts.filter((a) => !gone.includes(a.id));
  }
  return state.people;
}

async function newDm() {
  const all = (await people()).filter((p) => p.id !== session.account.id && p.handle !== "furnace").sort((a, b) => a.name.localeCompare(b.name));
  const chosen = await dialog((close) => {
    const rows = all.map((p) => el("label", { class: "row", "data-find": `${p.name} ${p.handle}`.toLowerCase() }, el("input", { type: "checkbox", name: "who", value: p.id }), person(p), el("span", { class: "muted small" }, `@${p.handle}`)));
    return el("form", { onsubmit: (e) => { e.preventDefault(); close(new FormData(e.target).getAll("who")); } },
      el("h2", {}, "New direct message"),
      el("input", { type: "search", placeholder: "Find people", "aria-label": "Find people", oninput: (e) => { const q = e.target.value.trim().toLowerCase(); for (const r of rows) r.hidden = !r.dataset.find.includes(q); } }),
      el("div", { class: "choices" }, rows), buttons(close, "Open"));
  });
  if (!chosen?.length) return;
  const want = [...chosen, session.account.id].sort().join();
  const have = state.spaces.find((s) => s.kind === "dm" && !s.archived && (s.people || []).map((p) => p.id).sort().join() === want);
  if (have) return to(`s/${have.id}`);
  const id = await Device.newId("s");
  const names = all.filter((p) => chosen.includes(p.id)).map((p) => p.name).join(", ");
  await sendMany([
    { space: id, op: { kind: "space_create", name: [...names].slice(0, 100).join(""), topic: "", space_kind: "dm", project: false } },
    ...chosen.map((account) => ({ space: id, op: { kind: "member_set", account, role: "member" } })),
  ]);
  await loadSpaces();
  to(`s/${id}`);
}

async function addSpace() {
  const { spaces } = await api("GET", "/v1/spaces/joinable");
  const r = await dialog((close) => el("div", {},
    el("h2", {}, "Join a space"),
    spaces.length ? el("ul", { class: "choices" }, spaces.map((s) => el("li", { class: "row" },
      el("span", {}, el("strong", {}, s.name), el("span", { class: "muted small" }, ` ${s.topic || ""} · ${s.members} ${s.members === 1 ? "member" : "members"}`)),
      el("button", { class: "small quiet", onclick: () => close({ join: s.id }) }, "Join")))) : el("p", { class: "muted" }, "You're in every open space."),
    el("form", { onsubmit: (e) => { e.preventDefault(); const f = new FormData(e.target); close({ name: f.get("name").trim(), topic: f.get("topic").trim(), kind: f.get("closed") ? "closed" : "open" }); } },
      el("h2", {}, "Make a space"),
      el("label", {}, "Name ", el("input", { name: "name", maxlength: 100, required: true })),
      el("label", {}, "What it's for ", el("input", { name: "topic", maxlength: 250 })),
      el("label", { class: "row" }, el("input", { type: "checkbox", name: "closed" }), "Only people who are invited"),
      buttons(close, "Make it"))));
  if (!r) return;
  const id = r.join || (await Device.newId("s"));
  await send(id, r.join
    ? { kind: "member_set", account: session.account.id, role: "member" }
    : { kind: "space_create", name: r.name, topic: r.topic, space_kind: r.kind, project: false });
  await loadSpaces();
  to(`s/${id}`);
}

async function showMembers(id) {
  const s = space(id);
  const members = await loadMembers(id, true);
  const manage = ["owner", "admin"].includes(s.role) && s.kind !== "dm";
  const others = manage ? (await people()).filter((p) => !members.some((m) => m.person.id === p.id)) : [];
  const r = await dialog((close) => el("div", {},
    el("h2", {}, `${spaceName(s)}: ${members.length} ${members.length === 1 ? "member" : "members"}`),
    el("ul", { class: "choices" }, members.map((m) => el("li", { class: "row" }, person(m.person), el("span", { class: "muted small" }, m.role === "reviewer" ? "artisan" : m.role)))),
    members.unlisted ? el("p", { class: "muted small" }, members.unlisted === 1 ? "An admin who isn't listed is also here." : `${members.unlisted} admins who aren't listed are also here.`) : null,
    others.length ? el("form", { class: "row", onsubmit: (e) => { e.preventDefault(); close({ add: new FormData(e.target).get("who") }); } },
      el("select", { name: "who", "aria-label": "Person or agent to add" }, others.map((p) => el("option", { value: p.id }, `${p.name}${p.agent ? " (agent)" : ""}`))), el("button", { class: "small" }, "Add")) : null,
    el("div", { class: "row end" }, s.kind !== "dm" ? el("button", { class: "quiet", onclick: () => close({ leave: true }) }, "Leave this space") : null, el("button", { class: "main", onclick: () => close(null) }, "Done"))));
  if (r?.add) {
    const p = others.find((x) => x.id === r.add);
    await send(id, { kind: "member_set", account: r.add, role: p.agent ? "agent" : "member" });
    say(`Added ${p.name}`);
    return showMembers(id);
  }
  if (r?.leave && (await sure(`Leave ${spaceName(s)}?`, "Leave"))) {
    await send(id, { kind: "member_remove", account: session.account.id });
    await loadSpaces();
    to("needs");
  }
}

// --- sign in ---------------------------------------------------------------------

async function showSignIn() {
  document.title = "Blastfurnace";
  $("app").hidden = true;
  $("signin").hidden = false;
  try { $("server-name").textContent = (await (await fetch("/.well-known/blastfurnace")).json()).server || location.host; } catch { $("server-name").textContent = location.host; }
}

$("signin-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const f = new FormData(e.target);
  $("signin-error").textContent = "";
  e.submitter.disabled = true;
  try {
    const key = await Device.key();
    const name = `Web browser (${navigator.userAgent.match(/(Firefox|Edg|Chrome|Safari)\/[\d.]+/)?.[0] || "unknown"})`;
    const handle = f.get("handle").trim().replace(/^@/, "");
    const body = { handle, password: f.get("password"), device: { public: key.public, name } };
    let r;
    try { r = await api("POST", "/v1/login", body); } catch (err) {
      if (err.code !== "mfa_required") throw err;
      const second = await secondFactor(() => api("POST", "/v1/passkeys/options", { handle }));
      if (!second) throw err;
      r = await api("POST", "/v1/login", { ...body, ...second });
    }
    session = { token: r.token, account: r.account, device: r.device };
    await Device.setSession(session);
    e.target.reset();
    start();
  } catch (err) { $("signin-error").textContent = err.message; } finally { e.submitter.disabled = false; }
});

async function signOut(callServer = true) {
  if (callServer && session) { try { await api("POST", "/v1/logout"); } catch {} }
  for (const p of state.images.values()) p.then((u) => URL.revokeObjectURL(u)).catch(() => {});
  const turn = state.turn;
  session = null;
  state = fresh();
  state.turn = turn + 1;
  $("view").replaceChildren();
  $("space-list").replaceChildren();
  $("dm-list").replaceChildren();
  $("words").value = "";
  if ($("dialog").open) $("dialog").close();
  await Device.forget();
  showSignIn();
}

// --- the side ----------------------------------------------------------------------

async function loadSpaces() {
  const [r, lanes, status] = await Promise.all([api("GET", "/v1/view/spaces"), api("GET", "/v1/view/lanes"), api("GET", "/v1/status").catch(() => [])]);
  state.spaces = r.spaces;
  state.me = r.me;
  state.seq = Math.max(state.seq, r.seq || 0);
  state.lanes = lanes;
  state.status = new Map(status.map((s) => [s.account, s]));
  drawSide();
  tell(lanes.needs_you);
}

function drawSide() {
  const here = where();
  const at = here.kind === "p" ? `s/${state.detail?.card.space}` : here.kind === "s" ? `s/${here.id}` : here.kind;
  const item = (hash, label, count, quiet) => el("li", {}, el("a", { href: `#${hash}`, "aria-current": at === hash ? "page" : null, class: count && !quiet ? "unread" : "" },
    label, count ? el("span", { class: "badge", "aria-label": `${count} unread` }, String(count)) : null));
  $("me").replaceChildren(state.me ? person(state.me) : "");
  const needs = state.lanes?.needs_you.length || 0;
  $("places").replaceChildren(item("needs", "Needs you", needs), item("all", "Everything", 0), item("agents", "Agents", 0));
  const live = state.spaces.filter((s) => !s.archived);
  const row = (s) => item(`s/${s.id}`, el("span", { class: "name" }, spaceName(s)), s.muted ? 0 : s.unread_posts);
  $("space-list").replaceChildren(...live.filter((s) => s.kind !== "dm").map(row));
  $("dm-list").replaceChildren(...live.filter((s) => s.kind === "dm").map(row));
  document.title = `${needs ? `(${needs}) ` : ""}${$("title").textContent || "Blastfurnace"}`;
  $("notify").hidden = !("Notification" in window) || Notification.permission !== "default";
}

// A notification for each thing that newly needs you, while the page is
// open but not in front. The first look only remembers what's there.
function tell(items) {
  const now = new Map(items.map((i) => [i.card.id, `${i.card.activity_seq}`]));
  const before = state.told;
  state.told = now;
  if (!before || !document.hidden || !("Notification" in window) || Notification.permission !== "granted") return;
  if (state.status.get(session.account.id)?.presence === "dnd") return;
  for (const i of items.filter((x) => before.get(x.card.id) !== now.get(x.card.id)).slice(0, 3)) {
    try {
      const n = new Notification(i.card.title, { body: i.reasons[0] || "", tag: i.card.id });
      n.onclick = () => { window.focus(); to(`p/${i.card.id}`); n.close(); };
    } catch { /* Some phones only let a service worker do this. */ }
  }
}

async function loadMembers(id, again) {
  if (again || !state.members.has(id)) {
    const r = await api("GET", `/v1/view/space/${enc(id)}/members`);
    r.members.unlisted = r.unlisted_admins || 0;
    state.members.set(id, r.members);
  }
  return state.members.get(id);
}

// --- where you are -------------------------------------------------------------------

function where() {
  const [kind, ...rest] = location.hash.slice(1).split("/");
  let id = rest.join("/");
  try { id = decodeURIComponent(id); } catch {}
  return ["needs", "all", "agents", "s", "p", "find"].includes(kind) ? { kind, id } : { kind: "needs", id: "" };
}
function to(hash) {
  if (location.hash === `#${hash}`) show(); else location.hash = hash;
}
addEventListener("hashchange", () => { if (session) show(); });

const VIEWS = { needs: viewNeeds, all: viewFeed, s: viewFeed, agents: viewAgents, p: viewPost, find: viewFind };

// Goes to where the address says. A slower earlier page never draws over a
// later one.
async function show() {
  keepDraft();
  $("news").hidden = true;
  const turn = ++state.turn;
  const at = where();
  document.body.classList.remove("side");
  $("menu").setAttribute("aria-expanded", "false");
  $("view").setAttribute("aria-busy", "true");
  $("composer").hidden = true;
  if (at.kind !== "find") $("search").q.value = "";
  $("tools").replaceChildren();
  state.detail = null;
  state.feed = null;
  state.feedMore = false;
  try {
    await draw(at, turn);
    if (turn !== state.turn) return;
    if (!$("view").querySelector(".chat")) $("view").scrollTop = 0;
    if (at.kind === "p") $("view").querySelector(".new")?.scrollIntoView({ block: "center" });
    $("main").focus({ preventScroll: true });
  } catch (err) {
    if (turn !== state.turn || !session) return;
    heading("Couldn't open this");
    $("view").replaceChildren(empty(err.message, el("button", { class: "quiet", onclick: show }, "Try again")));
  } finally { if (turn === state.turn) $("view").removeAttribute("aria-busy"); }
}

async function draw(at, turn) {
  const nodes = await VIEWS[at.kind](at.id, () => turn === state.turn);
  if (turn !== state.turn || !nodes) return;
  $("view").replaceChildren(...nodes);
  drawSide();
}

function heading(title, sub, { back } = {}) {
  $("title").textContent = title;
  $("subtitle").textContent = sub || "";
  $("back").hidden = !back;
  $("back").onclick = () => to(back || "needs");
}

// News came: the side and this page, unless someone is writing in it (then a
// line says there's news). `done` is the run whose buttons were just used.
async function refresh(done) {
  await loadSpaces();
  const writing = (q) => [...document.querySelectorAll(q)].some((x) => !done?.contains(x) && (x.tagName === "LI" || x.value.trim()));
  let on = document.activeElement?.closest?.("#view textarea, #view select, #view input, #view .picker");
  if (done?.contains(on)) on = null;
  // Anything half written, and the menu in use.
  state.stale = Boolean(on?.value || on?.matches(".picker, select") || writing("#view .remarks li, #view textarea"));
  $("news").hidden = !state.stale;
  if (state.stale) return;
  const v = $("view"), top = v.scrollTop, end = v.scrollHeight - v.clientHeight - top < 60;
  const folds = () => [...v.querySelectorAll("[data-run]")].flatMap((r) => [...r.querySelectorAll("details")].map((d, i) => [`${r.dataset.run} ${i}`, d]));
  const were = new Map(folds().map(([k, d]) => [k, d.open]));
  await draw(where(), state.turn);
  for (const [k, d] of folds()) if (were.has(k)) d.open = were.get(k);
  v.scrollTop = end && (where().kind === "p" || v.querySelector(".chat")) ? v.scrollHeight : top;
}
$("view").addEventListener("focusout", () => { if (state.stale) setTimeout(() => refresh().catch(fail), 200); });

// --- pages -----------------------------------------------------------------------------

function postRow(c, why) {
  return el("li", { class: c.unread || c.unread_comments ? "unread" : "" },
    el("a", { href: `#p/${c.id}`, class: "post" },
      el("span", { class: "row" }, face(c.author), el("span", { class: "headline" }, c.title), c.unread_comments ? el("span", { class: "badge" }, `${c.unread_comments} new`) : null),
      why?.length ? el("span", { class: "why small" }, why.join(" · ")) : null,
      c.preview && c.preview !== c.title ? el("span", { class: "preview" }, plain(c.preview)) : null,
      el("span", { class: "muted small" }, [c.author.name, where().kind === "s" ? null : c.space_name, ago(c.activity_at),
        c.comment_count ? `${c.comment_count} ${c.comment_count === 1 ? "reply" : "replies"}` : null,
        c.active_runs ? `${c.active_runs} ${c.active_runs === 1 ? "agent" : "agents"} working` : null].filter(Boolean).join(" · "))));
}

async function viewNeeds() {
  if (!state.lanes) await loadSpaces();
  const l = state.lanes;
  heading("Needs you", "Mentions, replies, approvals and work given to you");
  const lane = (title, list) => (list.length ? [el("h2", {}, title), el("ul", { class: "posts" }, list.map((i) => postRow(i.card, i.reasons)))] : []);
  const out = [...lane("Now", l.needs_you), ...lane("From agents", l.agent_reports), ...lane("Following", l.following)];
  if (l.my_tasks.length) {
    out.push(el("h2", {}, "Your tasks"), el("ul", { class: "posts" }, l.my_tasks.map((t) => el("li", {}, el("a", { href: `#p/${t.post}`, class: "post" },
      el("span", { class: "headline" }, t.title), el("span", { class: "muted small" }, [t.space_name, t.due ? `due ${new Date(t.due).toLocaleDateString()}` : null, t.status].filter(Boolean).join(" · ")))))));
  }
  return out.length ? out : [empty("Nothing needs you now.")];
}

async function viewFeed(id, now) {
  const s = id ? space(id) : null;
  if (id && !s) throw new Error("You're not in that space, or it's gone.");
  const count = Math.max(50, state.feed?.length || 0);
  if (s?.kind === "dm" && !s.e2ee) return viewDm(s, now);
  const r = await api("GET", `/v1/view/feed?limit=${Math.min(200, count)}${id ? `&space=${enc(id)}` : ""}`);
  if (!now()) return null;
  let posts = r.posts;
  // Pages past the first 200 stay as they were read.
  if (state.feed?.length > posts.length) posts = [...posts, ...state.feed.filter((p) => !posts.some((q) => q.id === p.id))];
  state.feedMore = state.feedMore === "end" ? "end" : r.posts.length >= Math.min(200, count);
  state.feed = posts;
  heading(s ? spaceName(s) : "Everything", s ? s.topic : "The latest from all your spaces");
  if (s) {
    $("tools").replaceChildren(el("button", { class: "quiet small", onclick: () => showMembers(id).catch(fail) }, `${s.members} ${s.members === 1 ? "member" : "members"}`));
    compose({ mode: "post", space: id });
  }
  const shown = posts.filter((p) => !p.deleted);
  const more = el("button", { class: "quiet", onclick: async (e) => {
    e.target.disabled = true;
    try {
      const last = state.feed.at(-1);
      const n = await api("GET", `/v1/view/feed?limit=50&before=${last.activity_seq}${id ? `&space=${enc(id)}` : ""}`);
      if (!now()) return;
      if (n.posts.length < 50) state.feedMore = "end";
      state.feed.push(...n.posts.filter((p) => !state.feed.some((q) => q.id === p.id)));
      $("view").querySelector(".posts").replaceChildren(...state.feed.filter((p) => !p.deleted).map((p) => postRow(p)));
      if (state.feedMore === "end") e.target.remove();
    } catch (err) { fail(err); } finally { e.target.disabled = false; }
  } }, "Show older");
  return [
    s?.e2ee ? el("p", { class: "notice" }, "This space is end-to-end encrypted. Only the Mac, iPhone and command line apps hold its keys, so a browser can't show what's written here.") : null,
    shown.length ? el("ul", { class: "posts" }, shown.map((p) => postRow(p))) : empty("Nothing here yet. Say something below."),
    state.feedMore === true ? more : null,
  ].filter(Boolean);
}

// A direct message reads as a chat: oldest first, whole messages.
async function viewDm(s, now) {
  const first = $("title").textContent !== spaceName(s) || !$("view").querySelector(".chat");
  const want = Math.min(200, state.feedMore || 50);
  const r = await api("GET", `/v1/view/feed?whole=true&limit=${want}&space=${enc(s.id)}`);
  if (!now()) return null;
  heading(spaceName(s), s.people?.length > 2 ? `${s.people.length} people` : "");
  compose({ mode: "post", space: s.id });
  const list = r.posts.filter((p) => !p.deleted).sort((a, b) => a.created_at - b.created_at);
  const mine = (p) => p.author.id === session.account.id;
  const unread = r.posts.filter((p) => p.unread);
  if (unread.length && !document.hidden) {
    api("PUT", "/v1/readstate", { marks: unread.map((p) => ({ post: p.id, seen: { value: p.activity_seq, at: Date.now() } })) }).then(() => session && loadSpaces()).catch(() => {});
  }
  if (first) setTimeout(() => { if (now()) $("view").scrollTop = $("view").scrollHeight; }, 0);
  let before = null;
  return [
    r.posts.length >= want && want < 200 ? el("button", { class: "quiet", onclick: () => { state.feedMore = want + 50; refresh().catch(fail); } }, "Show older") : null,
    list.length ? el("ol", { class: "chat" }, list.map((p) => {
      const joined = before && before.author.id === p.author.id && p.created_at - before.created_at < 300000;
      before = p;
      return el("li", { class: joined ? "joined" : "" },
        joined ? null : el("div", { class: "row" }, person(p.author), el("span", { class: "muted small" }, when(p.created_at))),
        words(p.body ? (p.body.startsWith(p.title.replace(/…$/, "")) ? p.body : `${p.title}\n\n${p.body}`) : p.title),
        p.files?.length ? el("div", { class: "files" }, p.files.map(fileView)) : null,
        el("span", { class: "row tools" }, reactions(p.id, p.reactions, s.id),
          el("a", { href: `#p/${p.id}`, class: "small" }, p.comment_count ? `${p.comment_count} ${p.comment_count === 1 ? "reply" : "replies"}` : "Reply"),
          mine(p) ? el("button", { class: "link small", onclick: async (e) => { if (await sure("Delete this message? This can't be undone.", "Delete")) go(e.target, () => send(s.id, { kind: "delete", target: p.id })); } }, "Delete") : null));
    })) : empty("Say hello."),
  ].filter(Boolean);
}

async function viewFind(q, now) {
  heading(`“${q}”`, "Searching…");
  $("search").q.value = q;
  // What people wrote, then the Library, the team's memory and the calendar.
  const [said, team] = await Promise.all([api("GET", `/v1/view/search?q=${enc(q)}`), api("GET", `/v1/search?q=${enc(q)}&limit=20`).catch(() => ({ hits: [] }))]);
  if (!now()) return null;
  const hits = [...said.hits, ...team.hits];
  heading(`“${q}”`, `${hits.length} found`);
  if (!hits.length) return [empty("Nothing matches. Try fewer words, or from:handle and in:#space.")];
  return [el("ul", { class: "posts" }, hits.map((h) => el("li", {}, el(h.post ? "a" : "div", { href: h.post ? `#p/${h.post}` : null, class: "post" },
    el("span", { class: "headline" }, h.post_title), el("span", { class: "preview" }, plain(h.snippet)),
    el("span", { class: "muted small" }, [h.author?.name, h.space_name, h.at ? ago(h.at) : null].filter(Boolean).join(" · "))))))];
}

async function viewAgents(_, now) {
  const [live, review, recent] = await Promise.all([api("GET", "/v1/runs?state=active&limit=100"), api("GET", "/v1/reviews/inbox"), api("GET", "/v1/runs?limit=30")]);
  if (!now()) return null;
  heading("Agents", live.runs.length ? `${live.runs.length} at work` : "None at work");
  const seen = new Set([...live.runs, ...review.runs].map((r) => r.id));
  const rest = recent.runs.filter((r) => !seen.has(r.id));
  const part = (title, runs) => (runs.length ? [el("h2", {}, title), ...runs.map((r) => runView(r, app))] : []);
  const out = [...part("At work", live.runs), ...part("Ready for you to review", review.runs), ...part("Earlier", rest)];
  // The form stays as it is while someone fills it in.
  const spaces = state.spaces.filter((s) => canWrite(s) && s.kind !== "dm");
  return [$("view").querySelector(".start") || startForm(app, spaces, loadMembers), ...out];
}

async function viewPost(id, now) {
  const d = await api("GET", `/v1/view/post/${enc(id)}?depth=64`);
  if (!now()) return null;
  const first = !state.detail;
  // What was new when you came stays marked while you're here.
  const news = first ? new Set() : state.detail.news;
  for (const x of d.comments) if (x.unread && x.author.id !== session.account.id) news.add(x.id);
  state.detail = Object.assign(d, { news });
  const c = d.card, s = space(c.space);
  heading(c.title, "", { back: `s/${c.space}` });
  $("subtitle").replaceChildren(el("a", { href: `#s/${c.space}` }, s ? spaceName(s) : c.space_name));
  if (first && canWrite(s)) compose({ mode: "reply", space: c.space, post: c.id });
  const mine = (p) => p.id === session.account.id;
  const tools = (target, author, body, isPost) => el("span", { class: "row tools" }, reactions(target.id, target.reactions, c.space),
    canWrite(s) && !isPost ? el("button", { class: "link small", onclick: () => compose({ mode: "reply", space: c.space, post: c.id, parent: target.id, to: author.name }) }, "Reply") : null,
    canWrite(s) && mine(author) ? [
      el("button", { class: "link small", onclick: () => compose({ mode: "edit", space: c.space, post: c.id, target: target.id, isPost, title: isPost ? c.title : null, body }) }, "Edit"),
      el("button", { class: "link small", onclick: async (e) => {
        if (!(await sure(isPost ? "Delete this post and hide its replies? This can't be undone." : "Delete this reply? This can't be undone.", "Delete"))) return;
        go(e.target, async () => { await send(c.space, { kind: "delete", target: target.id }); if (isPost) to(`s/${c.space}`); });
      } }, "Delete")] : null);
  const comment = (x) => (x.deleted && !x.replies ? null : el("li", { id: `c-${x.id}`, class: `${x.kind === "system" ? "system" : ""} ${news.has(x.id) ? "new" : ""} d${Math.min(x.depth, 6)}` },
    x.deleted ? el("p", { class: "muted small" }, "Deleted") : [
      el("div", { class: "row" }, person(x.author), el("span", { class: "muted small" }, when(x.created_at), x.edited_at ? " · edited" : ""), x.id === d.answer ? el("span", { class: "tag ok" }, "Answer") : null),
      words(x.body), cardView(x.card, x), filesOf(x.id), x.hidden_replies ? el("p", { class: "muted small" }, `${x.hidden_replies} more below, too deep to show here`) : null, x.moved_to ? el("a", { href: `#p/${x.moved_to}`, class: "small" }, "This went on in its own post") : null,
      tools(x, x.author, x.body, false)]));
  // Read on this device: read everywhere.
  if (!document.hidden && c.activity_seq > d.seen_seq) {
    api("PUT", "/v1/readstate", { marks: [{ post: id, seen: { value: c.activity_seq, at: Date.now() } }] }).then(() => session && loadSpaces()).catch(() => {});
  }
  return [
    el("article", {},
      el("div", { class: "row" }, person(c.author), el("span", { class: "muted small" }, when(c.created_at), d.edited_at ? " · edited" : ""),
        c.post_type !== "discussion" ? el("span", { class: "tag" }, c.post_type) : null, c.state && c.state !== "open" ? el("span", { class: "tag" }, c.state) : null),
      words(d.body), cardView(c.card, null), filesOf(c.id), tools(c, c.author, d.body, true)),
    d.tasks.length ? el("section", {}, el("h2", {}, "Tasks"), el("ul", { class: "tasks" }, d.tasks.map((t) => taskRow(t, s)))) : null,
    d.runs.length ? el("section", {}, el("h2", {}, "Agents"), d.runs.map((r) => runView(r, app, { link: false }))) : null,
    d.branches.length ? el("section", {}, el("h2", {}, "Went on in"), el("ul", {}, d.branches.map((b) => el("li", {}, el("a", { href: `#p/${b.post}` }, b.title))))) : null,
    d.comments.length ? el("ol", { class: "comments" }, d.comments.map(comment).filter(Boolean)) : null,
  ].filter(Boolean);
}

function taskRow(t, s) {
  const done = t.status === "done";
  const box = el("input", { type: "checkbox", id: `t-${t.id}`, disabled: !canWrite(s), onchange: (e) => go(e.target, () => send(t.space, {
    kind: "task_set", task: t.id, post: t.post, comment: t.comment, title: t.title, owner: t.owner?.id, due: t.due,
    status: e.target.checked ? "done" : "todo", priority: t.priority, labels: t.labels,
  })) });
  box.checked = done;
  return el("li", { class: "row" }, box, el("label", { for: `t-${t.id}`, class: done ? "done" : "" }, t.title),
    el("span", { class: "muted small" }, [t.owner?.name, t.due ? new Date(t.due).toLocaleDateString() : null].filter(Boolean).join(" · ")));
}

// --- writing ----------------------------------------------------------------------------

const draftKey = (w) => (w.mode === "post" ? `s/${w.space}` : w.mode === "reply" ? `p/${w.post}` : null);
function keepDraft() {
  const k = draftKey(state.writing);
  if (k) state.drafts.set(k, { body: $("words").value, title: $("post-title").value, files: state.files });
}

function compose(w) {
  const same = state.writing.mode === w.mode && draftKey(state.writing) === draftKey(w) && !$("composer").hidden;
  if (same && w.mode === "post") return;
  keepDraft();
  const kept = same ? null : state.drafts.get(draftKey(w));
  state.writing = w;
  $("composer").hidden = false;
  if (!same) {
    $("words").value = w.mode === "edit" ? w.body : kept?.body || "";
    $("post-title").value = w.mode === "edit" ? w.title || "" : kept?.title || "";
    state.files = w.mode === "edit" ? [] : kept?.files || [];
  }
  $("post-title").hidden = !(w.mode === "post" && space(w.space)?.kind !== "dm") && !(w.mode === "edit" && w.isPost);
  $("attach").hidden = w.mode === "edit";
  $("words").placeholder = w.mode === "post" ? `Message ${spaceName(space(w.space))}` : w.mode === "edit" ? "" : "Reply";
  $("send").textContent = w.mode === "edit" ? "Save" : "Send";
  $("context").hidden = !(w.parent || w.mode === "edit");
  $("context-text").textContent = w.mode === "edit" ? "Editing" : w.parent ? `Replying to ${w.to}` : "";
  $("hint").textContent = /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘ Return to send" : "Ctrl Enter to send";
  if (w.parent || w.mode === "edit") $("words").focus();
  loadMembers(w.space).catch(() => {});
  drawFiles();
  grow();
}
$("context-stop").addEventListener("click", () => {
  const w = state.writing;
  if (w.mode === "edit") { state.writing = { mode: "none" }; $("composer").hidden = true; }
  compose({ mode: "reply", space: w.space, post: w.post });
});

// A post with no title takes its first line, as the apps do.
function titled(title, body) {
  if (title) return { title, body };
  const [line, ...rest] = body.split("\n");
  const plain = line.replace(/^#+\s*/, "").trim() || "Message";
  if ([...plain].length <= 120) return { title: plain, body: rest.join("\n").trim() };
  return { title: `${[...plain].slice(0, 100).join("")}…`, body };
}

$("composer").addEventListener("submit", async (e) => {
  e.preventDefault();
  const w = state.writing;
  const body = $("words").value.trim(), title = $("post-title").value.trim();
  if (state.files.some((f) => f.busy)) return say("Still uploading. Try again in a moment.");
  const files = state.files.filter((f) => f.ref);
  if (!body && !title && !files.length) return $("words").focus();
  $("send").disabled = true;
  try {
    const text = body || (title ? "" : files.map((f) => f.ref.name).join(", "));
    let target, ops, next = null;
    if (w.mode === "post") {
      target = await Device.newId("p");
      ops = [{ kind: "post_create", post: target, ...titled(title, text), post_type: "discussion", no_bump: false }];
      if (space(w.space)?.kind !== "dm") next = `p/${target}`;
    } else if (w.mode === "reply") {
      target = await Device.newId("c");
      ops = [{ kind: "comment_create", comment: target, post: w.post, parent: w.parent, body: text, comment_kind: "comment" }];
    } else {
      ops = [w.isPost ? { kind: "post_edit", post: w.target, title: title || w.title, body } : { kind: "comment_edit", comment: w.target, body }];
    }
    for (const f of files) ops.push({ kind: "attach", target, file: f.ref, on: true });
    await sendMany(ops.map((op) => ({ space: w.space, op })));
    // They may have gone somewhere else while it was sent.
    state.drafts.delete(draftKey(w));
    if (state.writing === w) {
      $("words").value = "";
      $("post-title").value = "";
      state.files = [];
      if (w.mode !== "post") { state.writing = { mode: "none" }; compose({ mode: "reply", space: w.space, post: w.post }); state.drafts.clear(); }
      drawFiles();
      grow();
      if (next) return to(next);
    }
    await refresh();
    if (w.mode === "reply" && !w.parent) $("view").scrollTop = $("view").scrollHeight;
  } catch (err) { fail(err); } finally { $("send").disabled = false; }
});

function grow() {
  const t = $("words");
  t.style.height = "auto";
  t.style.height = `${Math.min(t.scrollHeight + 2, innerHeight * 0.4)}px`;
}

// @handles from the space, as you type.
let pick = null;
function suggest() {
  const t = $("words");
  const m = /(?:^|[\s(])@([A-Za-z0-9._-]*)$/.exec(t.value.slice(0, t.selectionStart));
  const members = state.members.get(state.writing.space) || [];
  const q = m?.[1].toLowerCase();
  const list = m ? members.map((x) => x.person).filter((p) => p.id !== session.account.id && (p.handle.toLowerCase().startsWith(q) || p.name.toLowerCase().split(/\s+/).some((n) => n.startsWith(q)))).slice(0, 8) : [];
  pick = list.length ? { list, at: 0, len: q.length } : null;
  drawPick();
}
function drawPick() {
  $("suggest").hidden = !pick;
  $("suggest").replaceChildren(...(pick?.list || []).map((p, i) => el("li", { role: "option", id: `pick-${i}`, "aria-selected": String(i === pick.at), onmousedown: (e) => { e.preventDefault(); pick.at = i; take(); } }, person(p), el("span", { class: "muted small" }, `@${p.handle}`))));
  if (pick) $("words").setAttribute("aria-activedescendant", `pick-${pick.at}`); else $("words").removeAttribute("aria-activedescendant");
}
function take() {
  const t = $("words"), at = t.selectionStart;
  t.setRangeText(`${pick.list[pick.at].handle} `, at - pick.len, at, "end");
  pick = null;
  drawPick();
}
$("words").addEventListener("input", () => { grow(); suggest(); });
$("words").addEventListener("blur", () => { pick = null; drawPick(); });
$("words").addEventListener("keydown", (e) => {
  // Return while an input method is still choosing characters isn't ours.
  if (e.isComposing || e.keyCode === 229) return;
  if (pick) {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") { e.preventDefault(); pick.at = (pick.at + (e.key === "ArrowDown" ? 1 : pick.list.length - 1)) % pick.list.length; return drawPick(); }
    if (e.key === "Enter" || e.key === "Tab") { e.preventDefault(); return take(); }
    if (e.key === "Escape") { e.preventDefault(); pick = null; return drawPick(); }
  }
  if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) { e.preventDefault(); $("composer").requestSubmit(); }
});

// --- files --------------------------------------------------------------------------------

function drawFiles() {
  $("files").replaceChildren(...state.files.map((f) => el("li", { class: f.error ? "error" : "" }, `${f.name} ${f.error || (f.busy ? "(uploading…)" : "")}`,
    el("button", { type: "button", class: "link small", "aria-label": `Remove ${f.name}`, onclick: () => { state.files = state.files.filter((x) => x !== f); drawFiles(); } }, "Remove"))));
}
async function addFiles(list) {
  if ($("attach").hidden || $("composer").hidden) return;
  const mine = state.files;
  for (const file of list) {
    const f = { name: file.name || "Pasted picture.png", busy: true };
    mine.push(f);
    drawFiles();
    try {
      const mime = file.type || "application/octet-stream";
      f.ref = (await api("POST", `/v1/files/uploads?name=${enc(f.name)}&mime=${enc(mime)}`, file, { type: mime })).file;
    } catch (err) { f.error = `couldn't be uploaded: ${err.message}`; }
    f.busy = false;
    drawFiles();
  }
}
$("attach").addEventListener("click", () => $("file").click());
$("file").addEventListener("change", (e) => { addFiles([...e.target.files]); e.target.value = ""; });
$("words").addEventListener("paste", (e) => { if (e.clipboardData.files.length) { e.preventDefault(); addFiles([...e.clipboardData.files]); } });
$("main").addEventListener("dragover", (e) => { if (e.dataTransfer.types.includes("Files")) e.preventDefault(); });
$("main").addEventListener("drop", (e) => { if (e.dataTransfer.files.length) { e.preventDefault(); addFiles([...e.dataTransfer.files]); } });

// --- news -----------------------------------------------------------------------------------

// An admin's order that pauses all agents and automated work (`tools_down`):
// its notice stays on top until it is lifted.
function drawToolsDown(t) {
  const rev = t?.rev ?? 0;
  if (rev === state.down && $("tools-down").hidden === !t?.on) return;
  state.down = rev;
  $("tools-down").hidden = !t?.on;
  if (!t?.on) return;
  $("tools-down-words").replaceChildren(words(t.message || "All agents and automated work are paused. You can go on writing and working yourself; please don't start agents or automations elsewhere until this is lifted."));
  const by = t.by?.handle ? `Called by @${t.by.handle} ${when(t.since)}` : "";
  $("tools-down-by").textContent = t.edited_at ? `${by}, notice changed ${when(t.edited_at)}` : by;
}

// An account limited to areas (`access.areas`) has no open spaces to join
// and makes none. Answers whether that changed.
function drawAccess(a) {
  const rev = a?.rev ?? 0;
  $("add-space").hidden = Boolean(a?.areas);
  if (rev === (state.access ?? 0)) return false;
  state.access = rev;
  return true;
}

// One request waits at the server for the next events; anything new redraws
// the page from the views. Trouble backs off, up to half a minute.
async function listen(mine) {
  let wait = 1000;
  while (session === mine) {
    try {
      const r = await api("GET", `/v1/events?since=${state.seq}&wait=50&limit=200&tools_down=${state.down}&access=${state.access ?? 0}`);
      if (session !== mine) return;
      drawToolsDown(r.tools_down);
      if (drawAccess(r.access)) await loadSpaces();
      wait = 1000;
      $("offline").hidden = true;
      if (!r.entries.length) { state.seq = Math.max(state.seq, r.next); continue; }
      state.seq = r.next;
      if (r.entries.some((e) => /^(member|space)_/.test(e.event?.event?.op?.kind || e.event?.op?.kind || ""))) { state.members.clear(); state.people = null; }
      if (!r.more) await refresh();
      // Many events at once are one redraw, not many.
      await new Promise((ok) => setTimeout(ok, document.hidden ? 3000 : 400));
    } catch (err) {
      if (session !== mine) return;
      $("offline").textContent = "Can't reach the server. Trying again…";
      $("offline").hidden = false;
      await new Promise((ok) => setTimeout(ok, wait));
      wait = Math.min(wait * 2, 30000);
    }
  }
}
document.addEventListener("visibilitychange", () => { if (session && !document.hidden) refresh().catch(() => {}); });

// --- start -----------------------------------------------------------------------------------

$("search").addEventListener("submit", (e) => { e.preventDefault(); const q = e.target.q.value.trim(); if (q) to(`find/${enc(q)}`); });
$("signout").addEventListener("click", () => signOut());
$("add-dm").addEventListener("click", () => newDm().catch(fail));
$("add-space").addEventListener("click", () => addSpace().catch(fail));
$("notify").addEventListener("click", async () => { await Notification.requestPermission(); drawSide(); });
$("menu").addEventListener("click", () => $("menu").setAttribute("aria-expanded", String(document.body.classList.toggle("side"))));
addEventListener("keydown", (e) => {
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k" && session) { e.preventDefault(); document.body.classList.add("side"); $("search").q.focus(); $("search").q.select(); }
});

async function start() {
  $("signin").hidden = true;
  $("app").hidden = false;
  const mine = session;
  try { await loadSpaces(); } catch (err) { if (session !== mine) return; fail(err); }
  await show();
  listen(mine);
}

(async () => {
  session = await Device.session();
  if (session) start(); else showSignIn();
})();
