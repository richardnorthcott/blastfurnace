// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

// The week's charts, and the strip that shows a day of answers.
import { $, bytes, el, num, svg, table, when, clock } from "./kit.js";

const CHARTS = [
  { key: "events", title: "Events each hour", kind: "bar", unit: "events", show: num },
  { key: "people", title: "People writing each hour", kind: "bar", unit: "people", show: num },
  { key: "waiting", title: "Waiting to go out", kind: "line", unit: "items", show: num },
  { key: "disk_free_bytes", title: "Free disk", kind: "line", unit: "", show: bytes },
];

// A round number at or above v, for the top of an axis.
function roundUp(v, binary) {
  if (v <= 4) return binary ? Math.max(v, 1) : 4;
  const unit = binary ? 1024 ** Math.floor(Math.log(v) / Math.log(1024)) : 1;
  const x = v / unit;
  const p = 10 ** Math.floor(Math.log10(x));
  return [1, 2, 4, 6, 8, 10].find((k) => k * p >= x) * p * unit;
}

export function charts(history, now, opened) {
  return CHARTS.map((c) => {
    const pts = history.samples.filter((s) => s[c.key] != null).map((s) => ({ at: s.at, v: s[c.key] }));
    const fig = el("figure", { class: "chart card" }, el("figcaption", {}, c.title));
    if (!pts.length) {
      fig.append(el("p", { class: "muted" }, "No samples yet."));
      return fig;
    }
    const peak = pts.reduce((a, b) => (b.v > a.v ? b : a));
    const g = svg("svg", { role: "img", "aria-label": `${c.title}, last 7 days: latest ${c.show(pts.at(-1).v)} ${c.unit}, highest ${c.show(peak.v)} ${c.unit} at ${when(peak.at)}. The table below has every hour.` });
    fig.append(g, el("details", { "data-key": c.key, open: opened.has(c.key) }, el("summary", {}, "Show as a table"),
      el("div", {}, table(c.title, [["Hour", (p) => when(p.at)], [c.unit || "Size", (p) => c.show(p.v), true]], [...pts].reverse(), ""))));
    requestAnimationFrame(() => plot(g, c, pts, history, now));
    return fig;
  });
}

function plot(g, c, pts, history, now) {
  const W = g.clientWidth, H = g.clientHeight;
  if (!W) return;
  const L = 54, R = 8, T = 8, B = 22;
  const step = history.step_ms;
  const end = Math.max(Math.floor(now / step) * step, pts.at(-1).at) + step;
  const start = end - history.hours * step;
  const top = roundUp(Math.max(...pts.map((p) => p.v)), c.show === bytes);
  const x = (at) => L + ((at - start) / (end - start)) * (W - L - R);
  const y = (v) => T + (1 - v / top) * (H - T - B);
  g.setAttribute("viewBox", `0 0 ${W} ${H}`);
  for (const v of [0, top / 2, top]) {
    g.append(svg("line", { class: v ? "grid" : "axis", x1: L, x2: W - R, y1: y(v), y2: y(v) }),
      svg("text", { x: L - 6, y: y(v) + 4, "text-anchor": "end" }, c.show(v)));
  }
  const d = new Date(start);
  d.setHours(24, 0, 0, 0);
  const every = W < 420 ? 2 : 1;
  for (let i = 0; d.getTime() < end; i++, d.setDate(d.getDate() + 1)) {
    const px = x(d.getTime());
    if (i % every === 0 && px < W - 24) g.append(svg("text", { x: px, y: H - 6, "text-anchor": "middle" }, d.toLocaleDateString([], { weekday: "short", day: "numeric" })));
  }
  const w = (W - L - R) / history.hours;
  if (c.kind === "bar") {
    const bw = Math.max(1, w - (w > 4 ? 2 : w > 2 ? 1 : .4));
    for (const p of pts) if (p.v) g.append(svg("rect", { class: "bar", x: x(p.at) + (w - bw) / 2, y: Math.min(y(p.v), y(0) - 1), width: bw, height: Math.max(1, y(0) - y(p.v)), rx: Math.min(2, bw / 3) }));
  } else {
    // A gap where the server wasn't running, not a line across it.
    let path = "";
    pts.forEach((p, i) => { path += `${i && p.at - pts[i - 1].at <= step ? "L" : "M"}${x(p.at) + w / 2} ${y(p.v)}`; });
    const e = pts.at(-1);
    g.append(svg("path", { class: "line", d: path }), svg("circle", { class: "dot", cx: x(e.at) + w / 2, cy: y(e.v), r: 4 }));
  }
  const hair = svg("line", { class: "hair", y1: T, y2: H - B, visibility: "hidden" });
  g.append(hair);
  g.onpointermove = (ev) => {
    const r = g.getBoundingClientRect();
    const at = start + ((ev.clientX - r.left - L) / (W - L - R)) * (end - start) - step / 2;
    const p = pts.reduce((a, b) => (Math.abs(b.at - at) < Math.abs(a.at - at) ? b : a));
    const px = x(p.at) + w / 2;
    hair.setAttribute("x1", px);
    hair.setAttribute("x2", px);
    hair.setAttribute("visibility", "visible");
    tip(`${when(p.at)}: ${c.show(p.v)} ${c.unit}`, r.left + px + 10, r.top - 6);
  };
  g.onpointerleave = () => { $("tip").hidden = true; hair.setAttribute("visibility", "hidden"); };
}

function tip(text, left, top) {
  const t = $("tip");
  t.textContent = text;
  t.hidden = false;
  t.style.left = `${Math.max(4, Math.min(left, innerWidth - t.offsetWidth - 4))}px`;
  t.style.top = `${Math.max(4, top)}px`;
}

// The last day in half hours, as this computer saw it.
export function strip(s) {
  const size = 1_800_000, n = 48;
  const first = Math.floor(Date.now() / size) * size - (n - 1) * size;
  const cells = Array.from({ length: n }, () => ({ ok: 0, bad: 0 }));
  for (const x of s.slots) {
    const c = cells[Math.floor((x.at - first) / size)];
    if (c) { c.ok += x.ok; c.bad += x.bad; }
  }
  const words = s.answered == null ? "Not asked yet" : `Answered ${pct(s.answered)} of the time`;
  const bar = el("div", { class: "strip", role: "img", "aria-label": `${words} in the last 24 hours` }, cells.map((c, i) => {
    const cls = c.ok + c.bad === 0 ? "" : c.bad === 0 ? "ok" : c.ok === 0 ? "critical" : "warn";
    const say = { "": "not watching", ok: "answered", warn: `missed ${c.bad} of ${c.ok + c.bad}`, critical: "no answer" }[cls];
    const at = first + i * size;
    return el("i", {
      class: cls,
      onpointerenter: (e) => { const r = e.target.getBoundingClientRect(); tip(`${clock(at)} to ${clock(at + size)}: ${say}`, r.left, r.top - 32); },
      onpointerleave: () => { $("tip").hidden = true; },
    });
  }));
  return el("div", {}, bar, el("div", { class: "strip-words small muted" }, el("span", {}, words), el("span", {}, "last 24 h")));
}
// Never rounds a miss away.
export const pct = (x) => (x === 1 ? "100%" : `${Math.min(99.9, Math.floor(x * 1000) / 10)}%`);
