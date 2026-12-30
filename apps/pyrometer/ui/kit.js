// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

// Small things every screen uses. Text from a server is only ever set as
// text, never as HTML.

export const $ = (id) => document.getElementById(id);

export function el(tag, attrs = {}, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (v === true) e.setAttribute(k, "");
    else if (v !== false && v != null) e.setAttribute(k, v);
  }
  for (const k of kids.flat()) if (k != null) e.append(k);
  return e;
}
export function svg(tag, attrs = {}, text) {
  const e = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  if (text != null) e.textContent = text;
  return e;
}

export const UNKNOWN = "not known";
export const num = (n) => (n == null ? UNKNOWN : n.toLocaleString());
export function bytes(n) {
  if (n == null) return UNKNOWN;
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return `${i && n < 100 ? n.toFixed(1) : Math.round(n)} ${u[i]}`;
}
export function span(s) {
  if (s < 90) return `${Math.round(s)} s`;
  if (s < 5400) return `${Math.round(s / 60)} min`;
  if (s < 129600) return `${Math.round(s / 3600)} h`;
  return `${Math.floor(s / 86400)} days`;
}
export const ago = (ms) => (ms == null ? UNKNOWN : Date.now() - ms < 5000 ? "just now" : `${span(Math.max(0, (Date.now() - ms) / 1000))} ago`);
export const clock = (ms) => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
export const when = (ms) => new Date(ms).toLocaleString([], { weekday: "short", day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
export const day = (ms) => new Date(ms).toLocaleDateString([], { year: "numeric", month: "short", day: "numeric" });
export const plural = (n, one, more = `${one}s`) => `${num(n)} ${n === 1 ? one : more}`;

// A state is always a sign and words as well as a colour.
const STATES = {
  ok: ["ok", "✓", "All well"], warn: ["warn", "!", "Needs attention"], critical: ["critical", "✕", "Critical"],
  down: ["critical", "✕", "Down"], key: ["warn", "!", "Key refused"], unknown: ["", "…", "Asking"],
  pass: ["ok", "✓", "Passed"], fail: ["critical", "✕", "Failed"], skip: ["", "–", "Not run"],
  info: ["", "i", "Info"], error: ["warn", "!", "Failing"], sign_in: ["warn", "!", "Needs sign-in"], pending: ["", "…", "Waiting"], off: ["", "–", "Off"],
};
const known = (key) => STATES[key] || ["", "?", "Not known"];
export function state(key, words) {
  const [cls, sign, label] = known(key);
  return el("span", { class: `state ${cls}` }, el("span", { "aria-hidden": "true" }, sign), words || label);
}
export function sign(key) {
  const [cls, s, label] = known(key);
  return el("span", { class: `sign ${cls}`, role: "img", "aria-label": label, title: label }, s);
}

export const facts = (rows) => el("dl", { class: "facts" }, rows.filter(Boolean).flatMap(([k, v]) => [el("dt", {}, k), el("dd", {}, v)]));

// columns: [[heading, row => text or node, numeric?]]
export function table(label, columns, rows, empty) {
  if (!rows.length) return el("p", { class: "muted" }, empty);
  return el("div", { class: "scroll" }, el("table", { "aria-label": label },
    el("thead", {}, el("tr", {}, columns.map(([h, , n]) => el("th", { scope: "col", class: n ? "num" : "" }, h)))),
    el("tbody", {}, rows.map((r) => el("tr", {}, columns.map(([, f, n], i) => el(i ? "td" : "th", { scope: i ? null : "row", class: n ? "num" : "" }, f(r))))))));
}

// A dialog with a form. `send` may throw; its words are shown and the
// dialog stays. Answers true when it was sent.
export function ask({ title, body = [], yes, no = "Cancel", send = async () => {} }) {
  const d = $("dialog");
  const err = el("p", { class: "error", role: "alert" });
  const go = el("button", {}, yes);
  let sent = false;
  const f = el("form", {
    onsubmit: async (e) => {
      e.preventDefault();
      err.textContent = "";
      go.disabled = true;
      try { await send(new FormData(f)); sent = true; d.close(); } catch (x) { err.textContent = String(x?.message || x); } finally { go.disabled = false; }
    },
  }, el("h2", { id: "dialog-title" }, title), body, err,
  el("div", { class: "row end" }, no ? el("button", { type: "button", class: "quiet", onclick: () => d.close() }, no) : null, go));
  d.replaceChildren(f);
  d.showModal();
  return new Promise((ok) => d.addEventListener("close", () => { d.replaceChildren(); ok(sent); }, { once: true }));
}
