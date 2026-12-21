// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

// Agents' runs in the web client: what each is doing, and what a person
// can say to it. The server works out the ops; this browser signs them.

import { el, when } from "/web/text.js";
import { Device } from "/web/bf.js";

const STATE = {
  queued: "Waiting for a machine", running: "Working", waiting: "Needs approval",
  needs_approval: "Needs approval", paused: "Paused", done: "Done", failed: "Failed",
  stopped: "Stopped", cancelled: "Stopped", review: "Ready to review",
};
const LOOK = { running: "ok", waiting: "warn", needs_approval: "warn", review: "warn", failed: "critical" };
const MARK = { done: "✓", failed: "✕", running: "…", stopped: "–", needs_approval: "?" };

export const stateLabel = (s) => el("span", { class: `state ${LOOK[s] || ""}` }, STATE[s] || s);

const WHAT = { added: "New", deleted: "Deleted", renamed: "Renamed", changed: "" };

// A Git patch, file by file: `{path, old, what, lines: [{side, n, text, kind}]}`.
export function readPatch(patch) {
  const files = [];
  let f = null, a = 0, b = 0, body = false;
  const name = (t, side) => {
    t = t.replace(/\t$/, "").replace(/^"(.*)"$/, "$1");
    return t === "/dev/null" ? null : t.startsWith(side) ? t.slice(side.length) : t;
  };
  for (const l of patch.split("\n")) {
    if (l.startsWith("diff --git ")) {
      // Said twice: `a/<name> b/<name>`.
      const both = l.slice(13);
      f = { path: both.slice(Math.floor((both.length - 3) / 2) + 3), old: null, what: "changed", lines: [], add: 0, del: 0 };
      files.push(f);
      body = false;
    } else if (!f) continue;
    else if (l.startsWith("@@ ")) {
      const m = /^@@ -(\d+)(?:,\d+)? \+(\d+)/.exec(l);
      if (!m) continue;
      [a, b, body] = [+m[1], +m[2], true];
      f.lines.push({ kind: "at", text: l });
    } else if (body) {
      if (l[0] === "+") { f.add++; f.lines.push({ kind: "add", side: "new", n: b++, text: l.slice(1) }); }
      else if (l[0] === "-") { f.del++; f.lines.push({ kind: "del", side: "old", n: a++, text: l.slice(1) }); }
      else if (l[0] === " ") { a++; f.lines.push({ kind: "", side: "new", n: b++, text: l.slice(1) }); }
    } else if (l.startsWith("--- ")) f.old = name(l.slice(4), "a/");
    else if (l.startsWith("+++ ")) f.path = name(l.slice(4), "b/") || f.old;
    else if (l.startsWith("rename from ")) { f.old = l.slice(12); f.what = "renamed"; }
    else if (l.startsWith("rename to ")) f.path = l.slice(10);
    else if (l.startsWith("new file")) f.what = "added";
    else if (l.startsWith("deleted file")) f.what = "deleted";
    else if (l.startsWith("Binary files ")) f.lines.push({ kind: "at", text: "Not text, so there are no lines to show." });
  }
  return files;
}

// What a run changed, read when it's opened. `remark(path, line)` makes a
// line something to remark on, when the run can be sent back. Patches read
// are kept (a file never changes), so a redrawn page shows them at once.
const read = new Map();
function changes(file, app, remark) {
  const box = el("div", {}, el("p", { class: "muted" }, "Loading…"));
  let asked = false;
  const fill = (text) => {
    const files = readPatch(text);
    const left = text.split("diff --git ", 1)[0].split("\n").filter((l) => l.startsWith("Left out: "));
    box.replaceChildren(...files.map((f) => el("details", { class: "file", open: files.length <= 3 && f.lines.length <= 400 },
      el("summary", {}, el("code", {}, f.path), " ", WHAT[f.what] ? el("span", { class: "tag" }, WHAT[f.what]) : null,
        el("span", { class: "muted small" }, f.what === "renamed" ? ` was ${f.old} ` : " ", `+${f.add} −${f.del}`)),
      el("div", { class: "patch" }, f.lines.slice(0, 2000).map((l) => (l.kind === "at"
        ? el("div", { class: "at" }, l.text)
        : el("div", { class: l.kind },
          remark ? el("button", { class: "n", title: "Remark on this line", "aria-label": `Remark on line ${l.n}`, onclick: () => remark(l.side === "old" ? f.old || f.path : f.path, l) }, l.n) : el("span", { class: "n" }, l.n),
          el("code", {}, `${{ add: "+", del: "−" }[l.kind] || " "} ${l.text}`)))),
        f.lines.length > 2000 ? el("p", { class: "muted" }, `${f.lines.length - 2000} more lines. Save the file to see them all.`) : null))),
      ...left.map((l) => el("p", { class: "muted small" }, l)));
    if (!box.childNodes.length) box.append(el("p", { class: "muted" }, "Nothing changed."));
  };
  if (read.has(file)) { asked = true; fill(read.get(file)); }
  return el("details", { class: "changes", ontoggle: async (e) => {
    if (asked || !e.target.open) return;
    asked = true;
    try {
      const text = await (await app.api("GET", `/v1/files/${encodeURIComponent(file)}`, undefined, { raw: true })).text();
      if (read.size >= 20) read.delete(read.keys().next().value);
      read.set(file, text);
      fill(text);
    } catch (err) { asked = false; e.target.open = false; app.fail(err); }
  } }, el("summary", {}, "What changed"), box);
}

// `app`: { api, sendAll, person, open, go, fail, patchOf }
export function runView(run, app, { link = true } = {}) {
  const steps = Array.isArray(run.steps) ? run.steps : [];
  const act = (label, body, cls) => el("button", { class: `small ${cls || "quiet"}`, onclick: (e) => app.go(e.target, async () => {
    await app.sendAll(await app.api("POST", `/v1/runs/${encodeURIComponent(run.id)}/${body.path}`, body.json));
  }) }, label);
  const buttons = [];
  if (["queued", "running", "needs_approval", "waiting"].includes(run.state)) {
    buttons.push(act("Pause", { path: "control", json: { do: "pause" } }), act("Stop", { path: "control", json: { do: "stop" } }));
  }
  if (run.state === "paused") buttons.push(act("Resume", { path: "control", json: { do: "resume" } }), act("Stop", { path: "control", json: { do: "stop" } }));
  if (["failed", "stopped", "cancelled"].includes(run.state)) buttons.push(act("Try again", { path: "control", json: { do: "retry" } }));
  let back = null, remark = null;
  if (["done", "review"].includes(run.state) && (!run.review || run.review.state === "pending")) {
    const note = el("textarea", { rows: 2, placeholder: "What should change?", "aria-label": "What should change?" });
    const notes = [], list = el("ul", { class: "remarks" });
    const show = () => list.replaceChildren(...notes.map((n) => {
      const text = el("input", { value: n.text, placeholder: "What about this line?", "aria-label": `Remark on ${n.path} line ${n.line}`, oninput: (e) => { n.text = e.target.value; } });
      return el("li", {}, el("code", {}, `${n.path}:${n.line}`), text, el("button", { type: "button", class: "link small", onclick: () => { notes.splice(notes.indexOf(n), 1); show(); } }, "Remove"));
    }));
    remark = (path, l) => {
      if (!notes.some((n) => n.path === path && n.line === l.n && n.side === l.side)) notes.push({ path, line: l.n, side: l.side, text: "" });
      back.hidden = false;
      show();
      list.lastChild.querySelector("input").focus();
    };
    back = el("form", { class: "sendback", hidden: true, onsubmit: (e) => {
      e.preventDefault();
      const said = notes.filter((n) => n.text.trim());
      if (!note.value.trim() && !said.length) return note.focus();
      app.go(e.submitter, async () => app.sendAll(await app.api("POST", `/v1/runs/${encodeURIComponent(run.id)}/review`, { verdict: "send_back", note: note.value.trim() || undefined, notes: said })));
    } }, note, list, el("button", { class: "small" }, "Send back"));
    buttons.push(act("Accept", { path: "review", json: { verdict: "accept" } }, "main"),
      el("button", { class: "small quiet", onclick: () => { back.hidden = !back.hidden; if (!back.hidden) note.focus(); } }, "Ask for changes…"));
  }
  const patch = (run.artifacts || []).filter((a) => a.kind === "diff" && a.file).at(-1)?.file || app.patchOf?.(run);
  const total = steps.length, done = steps.filter((s) => s.state === "done").length;
  return el("div", { class: "run", "data-run": run.id },
    el("div", { class: "row" }, app.person(run.agent), stateLabel(run.state),
      total ? el("span", { class: "muted small" }, `${done} of ${total} steps`) : null,
      el("span", { class: "muted small" }, when(run.updated_at))),
    link && run.post_title ? el("button", { class: "link", onclick: () => app.open(run.post) }, run.post_title) : null,
    link ? el("div", { class: "muted small" }, `Asked by ${run.requested_by.name}${run.space_name ? ` in ${run.space_name}` : ""}${run.node_name ? ` · on ${run.node_name}` : ""}`) : null,
    run.summary ? el("p", {}, run.summary) : null,
    total ? el("details", { open: run.state === "running" },
      el("summary", {}, "Steps"),
      el("ol", { class: "steps" }, steps.slice(-40).map((s) => el("li", { class: s.state }, el("span", { "aria-hidden": "true" }, `${MARK[s.state] || "·"} `), s.text)))) : null,
    patch ? changes(patch, app, remark) : null,
    buttons.length ? el("div", { class: "row" }, buttons) : null, back);
}

// Answers what an ACP agent asks, as the apps do (`run_permission`): a
// signed comment with the choice, then the run goes on. The machine
// running it checks who signed both.
export async function answerPermission(app, detail, comment, action) {
  const option = action.params?.option, kind = action.params?.kind || "";
  const runId = (comment.card.fields || []).find((f) => f.label === "Run")?.value;
  const run = detail.runs.find((r) => r.id === runId);
  if (!run || run.state !== "needs_approval") throw new Error("That request was already answered.");
  const tool = (comment.card.fields || []).find((f) => f.label === "Tool")?.value || "";
  const verdict = kind.startsWith("allow") ? "Allowed" : "Denied";
  await app.send(detail.card.space, {
    kind: "comment_create", comment: await Device.newId("c"), post: detail.card.id, parent: comment.id,
    body: `**${verdict}** (${action.label}): ${tool}`, comment_kind: "comment",
    card: { kind: "acp_permission_answer", title: `${verdict}: ${action.label}`, fields: [
      { label: "Run", value: run.id }, { label: "Option", value: option }, { label: "Kind", value: kind }] },
  });
  await app.send(detail.card.space, {
    kind: "run_set", run: run.id, post: detail.card.id, agent: run.agent.id, state: "running",
    steps: run.steps || [], summary: `${verdict}: ${action.label}`,
  });
}

// Starts agents: those in the chosen space, since only they may work there.
export function startForm(app, spaces, members) {
  const list = el("fieldset", {}, el("legend", {}, "Agents"));
  const start = el("button", { class: "main" }, "Start");
  let turn = 0;
  const load = async (space) => {
    const mine = ++turn;
    start.disabled = true;
    let agents = [];
    try { agents = (await members(space)).map((m) => m.person).filter((p) => p.agent); } catch (err) { app.fail(err); }
    if (mine !== turn) return;
    list.replaceChildren(el("legend", {}, "Agents"), ...(agents.length
      ? agents.map((a, i) => el("label", { class: "row" }, el("input", { type: "checkbox", name: "agent", value: a.handle, checked: i === 0 && agents.length === 1 }), a.name))
      : [el("p", { class: "muted small" }, "No agents are in this space. A space admin can add one from its members.")]));
    start.disabled = !agents.length;
  };
  const pick = el("select", { name: "space", onchange: (e) => load(e.target.value) }, spaces.map((s) => el("option", { value: s.id }, s.name)));
  if (spaces.length) load(spaces[0].id);
  const box = el("details", { class: "start card" }, el("summary", {}, "Start an agent"), el("form", { onsubmit: (e) => {
    e.preventDefault();
    const f = new FormData(e.target);
    const chosen = f.getAll("agent");
    if (!chosen.length) return app.fail(new Error("Choose at least one agent."));
    app.go(start, async () => {
      const r = await app.api("POST", "/v1/agents/start", { space: f.get("space"), ask: f.get("ask").trim(), agents: chosen });
      await app.sendAll(r);
      e.target.reset();
      box.open = false;
      if (r.post) app.open(r.post);
    });
  } },
    el("label", {}, "Space ", pick),
    el("label", {}, "What should it do? ", el("textarea", { name: "ask", rows: 3, required: true })),
    list, start));
  return box;
}
