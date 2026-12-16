// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

// The Blastfurnace web client. It reads through /v1/view and sends events
// it signs itself (see bf.js). Text from the server is only ever set as
// text, never as HTML.

import { Device } from "/web/bf.js";

const $ = (id) => document.getElementById(id);
let session = null; // {token, account, device}
let spaces = [];
let current = { space: null, post: null };

function el(tag, attrs = {}, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else e.setAttribute(k, v);
  }
  for (const k of kids) if (k != null) e.append(k);
  return e;
}

function status(msg) {
  $("status").textContent = msg || "";
}

async function api(method, path, body) {
  const headers = { "content-type": "application/json" };
  if (session) headers.authorization = `Bearer ${session.token}`;
  const r = await fetch(path, { method, headers, body: body ? JSON.stringify(body) : undefined });
  const text = await r.text();
  let v;
  try { v = JSON.parse(text); } catch { v = { error: text }; }
  if (r.status === 401 && session) {
    await signOut(false);
    throw new Error("Signed out: please sign in again");
  }
  if (!r.ok) throw new Error(v.error || r.statusText);
  return v;
}

// Signs one op and sends it; throws if the server refuses it.
async function send(space, op) {
  const ev = await Device.sign(space, session.account.id, op);
  const r = await api("POST", "/v1/events", { events: [ev] });
  const res = (r.results || [])[0] || {};
  if (res.error) throw new Error(res.error);
  return res;
}

function ago(ms) {
  const s = (Date.now() - ms) / 1000;
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return new Date(ms).toLocaleDateString();
}

// --- sign in -----------------------------------------------------------------

async function showSignIn() {
  $("app").hidden = true;
  $("signin").hidden = false;
  try {
    const wk = await (await fetch("/.well-known/blastfurnace")).json();
    $("server-name").textContent = wk.server || location.host;
  } catch { $("server-name").textContent = location.host; }
}

$("signin-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const f = new FormData(e.target);
  $("signin-error").textContent = "";
  try {
    const key = await Device.key();
    const name = `Web browser (${navigator.userAgent.match(/(Firefox|Edg|Chrome|Safari)\/[\d.]+/)?.[0] || "unknown"})`;
    const r = await api("POST", "/v1/login", {
      handle: f.get("handle"), password: f.get("password"),
      device: { public: key.public, name },
    });
    session = { token: r.token, account: r.account, device: r.device };
    await Device.setSession(session);
    e.target.reset();
    start();
  } catch (err) {
    $("signin-error").textContent = err.message;
  }
});

async function signOut(callServer = true) {
  if (callServer && session) { try { await api("POST", "/v1/logout"); } catch {} }
  session = null;
  await Device.forget();
  showSignIn();
}
$("signout").addEventListener("click", () => signOut());

// --- spaces and feed -----------------------------------------------------------

async function loadSpaces() {
  const r = await api("GET", "/v1/view/spaces");
  spaces = r.spaces;
  $("me").textContent = r.me ? r.me.name : "";
  const ul = $("space-list");
  ul.replaceChildren(
    el("li", { class: current.space ? "" : "on", onclick: () => openSpace(null) }, "All spaces"),
    ...spaces.filter((s) => !s.archived).map((s) =>
      el("li", { class: current.space === s.id ? "on" : "", onclick: () => openSpace(s.id) },
        el("span", {}, s.kind === "dm" ? `@ ${s.name}` : s.name),
        s.unread ? el("span", { class: "badge" }, String(s.unread)) : null)),
  );
}

async function openSpace(id) {
  current = { space: id, post: null };
  history.replaceState(null, "", id ? `#${id}` : "#");
  $("post").hidden = true;
  $("feed").hidden = false;
  $("compose").hidden = true;
  const sp = spaces.find((s) => s.id === id);
  $("feed-title").textContent = sp ? sp.name : "All spaces";
  $("new-post").hidden = !sp || sp.role === "guest";
  await loadSpaces();
  await loadFeed();
}

async function loadFeed() {
  const q = current.space ? `?space=${encodeURIComponent(current.space)}` : "";
  const r = await api("GET", `/v1/view/feed${q}`);
  $("post-list").replaceChildren(...r.posts.map((p) =>
    el("li", { class: p.unread || p.unread_comments ? "unread" : "", onclick: () => openPost(p.id) },
      el("div", { class: "title" }, p.title),
      el("div", { class: "muted small" },
        `${p.author.name} · ${current.space ? "" : p.space_name + " · "}${ago(p.activity_at)}` +
        (p.comment_count ? ` · ${p.comment_count} comment${p.comment_count === 1 ? "" : "s"}` : "")),
      p.preview ? el("div", { class: "small" }, p.preview) : null)));
  if (!r.posts.length) $("post-list").append(el("li", { class: "muted" }, "Nothing here yet."));
}

$("new-post").addEventListener("click", () => { $("compose").hidden = false; $("compose").title.focus(); });
$("cancel-post").addEventListener("click", () => { $("compose").hidden = true; });
$("compose").addEventListener("submit", async (e) => {
  e.preventDefault();
  const f = new FormData(e.target);
  try {
    status("Signing and sending…");
    const post = await Device.newId("p");
    await send(current.space, {
      kind: "post_create", post, title: f.get("title").trim(), body: f.get("body"),
      post_type: "discussion", no_bump: false,
    });
    e.target.reset();
    e.target.hidden = true;
    status("");
    await openPost(post);
  } catch (err) { status(err.message); }
});

// --- a post ----------------------------------------------------------------------

function cardView(card, onAction) {
  if (!card) return null;
  return el("div", { class: "cardview" },
    el("strong", {}, card.title),
    el("dl", {}, ...(card.fields || []).flatMap((f) => [el("dt", {}, f.label), el("dd", {}, f.value)])),
    el("div", { class: "actions" }, ...(card.actions || [])
      .filter((a) => ["forge_action", "react"].includes(a.action))
      .map((a) => el("button", { onclick: () => onAction(a) }, a.label))));
}

async function cardAction(a) {
  const p = a.params || {};
  try {
    if (a.action === "react") {
      const d = await api("GET", `/v1/view/post/${encodeURIComponent(current.post)}`);
      await send(d.card.space, { kind: "react", target: current.post, emoji: p.emoji || "👍", on: true });
    } else if (a.action === "forge_action") {
      const body = { action: p.do };
      if (p.do === "comment") {
        const t = prompt("Comment");
        if (!t) return;
        body.body = t;
      } else if (p.do === "label") {
        const t = prompt("Labels, separated by commas");
        if (!t) return;
        body.labels = t.split(",").map((s) => s.trim()).filter(Boolean);
      }
      status("Sending to the forge…");
      await api("POST", `/v1/forge/${encodeURIComponent(p.post || current.post)}/action`, body);
    }
    status("Done.");
    setTimeout(() => openPost(current.post), 600);
  } catch (err) { status(err.message); }
}

async function openPost(id) {
  current.post = id;
  history.replaceState(null, "", `#${current.space || ""}/${id}`);
  const d = await api("GET", `/v1/view/post/${encodeURIComponent(id)}`);
  $("feed").hidden = true;
  $("post").hidden = false;
  $("post-title").textContent = d.card.title;
  $("post-meta").textContent = `${d.card.author.name} in ${d.card.space_name} · ${ago(d.card.created_at)}` + (d.edited_at ? " · edited" : "");
  $("post-card").replaceChildren(cardView(d.card.card, cardAction) || "");
  $("post-body").textContent = d.body;
  $("comments").replaceChildren(...d.comments.filter((c) => !c.deleted).map((c) =>
    el("li", { class: c.kind === "system" ? "system" : "", style: `margin-left:${Math.min(c.depth, 6) * 1.2}em` },
      el("div", { class: "muted small" }, `${c.author.name} · ${ago(c.created_at)}`),
      el("div", { class: "body" }, c.body),
      cardView(c.card, cardAction))));
  const sp = spaces.find((s) => s.id === d.card.space);
  $("reply").hidden = !sp || sp.role === "guest";
  // Read on this device: read everywhere.
  try {
    await api("PUT", "/v1/readstate", { marks: [{ post: id, seen: { value: d.card.activity_seq, at: Date.now() } }] });
  } catch {}
}

$("back").addEventListener("click", () => openSpace(current.space));
$("reply").addEventListener("submit", async (e) => {
  e.preventDefault();
  const f = new FormData(e.target);
  try {
    const d = await api("GET", `/v1/view/post/${encodeURIComponent(current.post)}`);
    status("Signing and sending…");
    await send(d.card.space, {
      kind: "comment_create", comment: await Device.newId("c"), post: current.post,
      parent: null, body: f.get("body"), comment_kind: "comment", anchor: null,
    });
    e.target.reset();
    status("");
    await openPost(current.post);
  } catch (err) { status(err.message); }
});

// --- start ------------------------------------------------------------------------

async function start() {
  $("signin").hidden = true;
  $("app").hidden = false;
  const [space, post] = location.hash.slice(1).split("/");
  try {
    await openSpace(space || null);
    if (post) await openPost(post);
  } catch (err) { status(err.message); }
}

(async () => {
  session = await Device.session();
  if (session) start(); else showSignIn();
})();
