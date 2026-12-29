// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

// Markdown as elements. It never makes HTML from text: each piece becomes
// an element or a text node, so nothing someone writes can run here.

export function el(tag, attrs = {}, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v == null || v === false) continue;
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else e.setAttribute(k, v === true ? "" : v);
  }
  for (const k of kids.flat()) if (k != null && k !== false) e.append(k);
  return e;
}

// Only addresses that open a page or a mail.
export function safeLink(href) {
  try {
    const u = new URL(href);
    return ["https:", "http:", "mailto:"].includes(u.protocol) ? u.href : null;
  } catch { return null; }
}

function link(href, kids) {
  const to = safeLink(href);
  if (!to) return el("span", {}, ...kids);
  return el("a", { href: to, target: "_blank", rel: "noopener noreferrer nofollow" }, ...kids);
}

// One pattern, tried from left to right; each piece's own words go through
// again, a few levels deep at most.
const PIECES = [
  [/`([^`\n]+)`/, (m) => el("code", {}, m[1])],
  [/\[([^\]\n]{1,500})\]\(([^()\s]{1,2000})\)/, (m, o, d) => link(m[2], inline(m[1], o, d))],
  // An address ends where Japanese, Chinese or Korean goes on without a space,
  // unless its host is in one of those.
  [/https?:\/\/(?:[!#-&(-;=?-_a-~]{1,2000}|[^\s\x00-\x7f][^\s<>"'`]{0,2000})/, (m) => {
    const url = m[0].replace(/[.,;:!?)\]]+$/, "");
    return [link(url, [url]), m[0].slice(url.length)];
  }],
  [/\*\*([^\n]+?)\*\*/, (m, o, d) => el("strong", {}, ...inline(m[1], o, d))],
  [/~~([^\n]+?)~~/, (m, o, d) => el("s", {}, ...inline(m[1], o, d))],
  [/\*([^\s*][^*\n]*)\*/, (m, o, d) => el("em", {}, ...inline(m[1], o, d))],
  [/(?<![\w])_([^\s_][^_\n]*)_(?!\w)/, (m, o, d) => el("em", {}, ...inline(m[1], o, d))],
  [/(?<![\w.])@([A-Za-z0-9][A-Za-z0-9._-]{0,63})/, (m, o) => {
    const h = m[1].replace(/[.\-_]+$/, "");
    const mine = h.toLowerCase() === o.me || ["here", "channel", "everyone"].includes(h.toLowerCase());
    return [el("span", { class: mine ? "mention me" : "mention" }, `@${h}`), m[1].slice(h.length)];
  }],
];

export function inline(text, o = {}, depth = 0) {
  if (depth > 5) return [text];
  const out = [];
  let rest = text;
  while (rest) {
    let best = null;
    for (const [re, make] of PIECES) {
      const m = re.exec(rest);
      if (m && (!best || m.index < best.m.index)) best = { m, make };
    }
    if (!best) { out.push(rest); break; }
    if (best.m.index) out.push(rest.slice(0, best.m.index));
    out.push(...[best.make(best.m, o, depth + 1)].flat().filter((x) => x !== ""));
    rest = rest.slice(best.m.index + best.m[0].length);
  }
  return out;
}

const ITEM = /^(\s*)([-*+]|\d{1,9}[.)])\s+(.*)$/;
const cells = (line) => line.trim().replace(/^\||\|$/g, "").split("|").map((c) => c.trim());

export function markdown(text, o = {}, depth = 0) {
  const lines = (text || "").replace(/\r\n?/g, "\n").split("\n");
  const out = [];
  let i = 0;
  const lines_to = (rows) => rows.flatMap((r, n) => (n ? [el("br"), ...inline(r, o)] : inline(r, o)));
  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) { i++; continue; }
    const fence = /^\s*(```+|~~~+)\s*([\w+#.-]*)/.exec(line);
    if (fence) {
      const code = [];
      i++;
      while (i < lines.length && !lines[i].trim().startsWith(fence[1])) code.push(lines[i++]);
      i++;
      out.push(codeBlock(code.join("\n"), fence[2]));
      continue;
    }
    const head = /^(#{1,6})\s+(.*)$/.exec(line);
    if (head) { out.push(el(`h${Math.min(6, head[1].length + 2)}`, {}, ...inline(head[2], o))); i++; continue; }
    if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) { out.push(el("hr")); i++; continue; }
    if (/^\s*>/.test(line)) {
      const q = [];
      while (i < lines.length && /^\s*>/.test(lines[i])) q.push(lines[i++].replace(/^\s*> ?/, ""));
      out.push(el("blockquote", {}, ...(depth < 5 ? markdown(q.join("\n"), o, depth + 1) : [q.join("\n")])));
      continue;
    }
    if (line.includes("|") && /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/.test(lines[i + 1] || "") && lines[i + 1].includes("|")) {
      const header = cells(line);
      const rows = [];
      i += 2;
      while (i < lines.length && lines[i].includes("|") && lines[i].trim()) rows.push(cells(lines[i++]));
      out.push(el("div", { class: "scroll", tabindex: "0" }, el("table", {},
        el("thead", {}, el("tr", {}, header.map((c) => el("th", {}, ...inline(c, o))))),
        el("tbody", {}, rows.map((r) => el("tr", {}, header.map((_, n) => el("td", {}, ...inline(r[n] || "", o)))))))));
      continue;
    }
    if (ITEM.test(line)) { const [list, next] = items(lines, i, o); out.push(list); i = next; continue; }
    const para = [];
    while (i < lines.length && lines[i].trim() && !/^\s*(```|~~~|>|#{1,6}\s)/.test(lines[i]) && !(para.length && ITEM.test(lines[i]))) para.push(lines[i++]);
    out.push(el("p", {}, ...lines_to(para)));
  }
  return out;
}

function items(lines, i, o, depth = 0) {
  const [, pad, mark] = ITEM.exec(lines[i]);
  const list = el(/\d/.test(mark) ? "ol" : "ul", /\d/.test(mark) ? { start: parseInt(mark, 10) } : {});
  let last = null;
  while (i < lines.length) {
    const m = ITEM.exec(lines[i]);
    if (!m) {
      if (last && /^\s{2,}\S/.test(lines[i])) { last.append(el("br"), ...inline(lines[i].trim(), o)); i++; continue; }
      break;
    }
    if (m[1].length < pad.length) break;
    if (m[1].length > pad.length + 1 && last && depth < 6) {
      const [sub, next] = items(lines, i, o, depth + 1);
      last.append(sub);
      i = next;
      continue;
    }
    const box = /^\[([ xX])\]\s+(.*)$/.exec(m[3]);
    last = box
      ? el("li", { class: "check" }, box[1] === " " ? "☐ " : "☑ ", ...inline(box[2], o))
      : el("li", {}, ...inline(m[3], o));
    list.append(last);
    i++;
  }
  return [list, i];
}

export function codeBlock(text, lang) {
  const copy = el("button", { type: "button", class: "quiet small copy", onclick: async () => {
    try { await navigator.clipboard.writeText(text); copy.textContent = "Copied"; } catch { copy.textContent = "Couldn't copy"; }
    setTimeout(() => { copy.textContent = "Copy"; }, 1500);
  } }, "Copy");
  const body = lang === "diff"
    ? text.split("\n").map((l) => el("span", { class: l.startsWith("+") ? "add" : l.startsWith("-") ? "del" : null }, l + "\n"))
    : [text];
  return el("div", { class: "code" },
    el("div", { class: "row small muted" }, el("span", {}, lang || "code"), copy),
    el("pre", { tabindex: "0" }, el("code", {}, ...body)));
}

// The words alone, for a line or two in a list.
export const plain = (text) => (text || "")
  .replace(/\[([^\]\n]+)\]\([^()\s]+\)/g, "$1")
  .replace(/(\*\*|~~|`)/g, "")
  .replace(/\|(\s*:?-+:?\s*\|)+/g, " ").replace(/\s*\|\s*/g, " ")
  .replace(/(^|\s)(#{1,6}|>)\s/g, "$1").trim();

export function ago(ms) {
  const s = (Date.now() - ms) / 1000;
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return new Date(ms).toLocaleDateString(undefined, { day: "numeric", month: "short", year: s > 2e7 ? "numeric" : undefined });
}

export const when = (ms) => el("time", { datetime: new Date(ms).toISOString(), title: new Date(ms).toLocaleString() }, ago(ms));

export function size(n) {
  if (n < 1024) return `${n} bytes`;
  const u = ["KB", "MB", "GB"];
  let v = n / 1024, i = 0;
  while (v >= 1024 && i < 2) { v /= 1024; i++; }
  return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${u[i]}`;
}
