// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

// Three made-up servers, for looking around without one. They answer the
// same calls as the app does and never touch the network.

const HOUR = 3_600_000, DAY = 24 * HOUR, GB = 1024 ** 3;

// The same numbers on every start.
function dice(seed) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function week(seed, busy, disk, now) {
  const r = dice(seed);
  const samples = [];
  for (let i = 167; i >= 0; i--) {
    const at = Math.floor(now / HOUR) * HOUR - i * HOUR;
    const d = new Date(at);
    const work = [0, 6].includes(d.getDay()) ? .18 : 1;
    const hour = Math.exp(-(((d.getHours() - 14) / 4.2) ** 2));
    const events = Math.round(busy * work * hour * (.7 + .6 * r()) + busy * .03 * r());
    samples.push({ at, events, people: Math.min(Math.ceil(events / 14), Math.round(busy / 11)), waiting: Math.round(6 * r() * hour), disk_free_bytes: Math.round((disk + i * .035) * GB) });
  }
  return { step_ms: HOUR, hours: 168, samples };
}

function slots(seed, ms, now, bad) {
  const r = dice(seed);
  return Array.from({ length: 288 }, (_, i) => {
    const at = Math.floor(now / 300_000) * 300_000 - (287 - i) * 300_000;
    const b = bad(i);
    return { at, ok: 5 - b, bad: b, ms: Math.round((5 - b) * ms * (.8 + .4 * r())) };
  });
}

const queue = (id, label, waiting = 0, failed_24h = 0, oldest_at = null) => ({ id, label, waiting, failed_24h, oldest_at });

function make(o, now) {
  const history = week(o.seed, o.busy, o.disk, now);
  const day = history.samples.slice(-24).reduce((n, s) => n + s.events, 0);
  const s = slots(o.seed, o.ms, now, o.bad);
  const ok = s.reduce((n, x) => n + x.ok, 0), bad = s.reduce((n, x) => n + x.bad, 0);
  return {
    id: o.id, name: o.name, url: o.url, muted: false, state: o.state, ok_at: now, ms: o.ms, fault: null,
    slots: s, slot_ms: 300_000, answered: ok / (ok + bad), report: null, history,
    doc: {
      format: 1, at: now, state: o.state, alerts: o.alerts,
      server: { name: o.name, version: o.version, protocol: 1, public_url: o.url, uptime_seconds: o.up * 86400, memory_peak_bytes: o.mem * 1024 ** 2, cpu_seconds: 5100 },
      storage: { data_bytes: o.data * GB, database_bytes: o.data * .3 * GB, log_bytes: .08 * GB, disk_free_bytes: o.disk * GB, key: { place: o.key, beside_database: o.key === "data" }, backup: { made_at: now - 7 * HOUR, checked_at: now - 3 * DAY } },
      network: { listeners: ["https://0.0.0.0:8640"], certificates: [{ name: new URL(o.url).hostname, expires_at: now + o.cert * DAY, days_left: o.cert }], tailscale: { on: true, wanted: true }, bonjour: { on: false, wanted: false }, discovery_peers: 4 },
      counts: { people: { active_24h: Math.round(o.people * .7), total: o.people }, agents: { active_24h: Math.ceil(o.people / 8), total: Math.ceil(o.people / 5) }, devices: { active_24h: o.people, total: o.people * 2 }, spaces: { total: Math.round(o.people * .8) } },
      events: { last_hour: history.samples.at(-1).events, last_24h: day },
      runs: { queued: 1, running: 3, failed_24h: o.failed, by_state: { running: 3, queued: 1, done: 418 } },
      queues: o.queues, connectors: { total: 4, failing: 0, ai_apps: 3, items: [] },
      federation: { on: true, peers: [{ domain: "partner.example", spaces: 3, state: "ok", last_sync_at: now - 40_000, waiting: 0, error: null }] },
      ai: { on: true, provider: "sample", model: "model", month_start: now - 20 * DAY, spend: [{ currency: "USD", amount: o.people * 1.37 }], tokens_in: 9_200_000, tokens_out: 810_000, unpriced_calls: 0 },
      audit: { entries: 18_204, intact: true, checked_at: now - 180_000, recent: [] },
      problems: { errors_1h: o.errors, warnings_1h: 0 }, viewer: { read_only: false, expires_at: null },
    },
  };
}

function all(now) {
  return [
    make({ id: "a", seed: 7, name: "Foundry", url: "https://foundry.example/", state: "ok", version: "1.1.0", busy: 420, disk: 412, ms: 18, up: 21, mem: 340, data: 61, key: "keychain", cert: 71, people: 46, failed: 0, errors: 0, bad: () => 0,
      alerts: [{ level: "ok", code: "all_well", message: "Nothing needs attention.", link: null }],
      queues: [queue("email", "Email"), queue("channels", "Messaging channels", 2), queue("webhooks", "Bot app deliveries")] }, now),
    make({ id: "b", seed: 21, name: "Studio Osaka", url: "https://studio.example/", state: "warn", version: "1.0.7", busy: 150, disk: 38, ms: 64, up: 9, mem: 210, data: 18, key: "data", cert: 12, people: 14, failed: 2, errors: 0, bad: (i) => (i > 118 && i < 124 ? 2 : 0),
      alerts: [{ level: "warn", code: "certificate_expiring", message: "The certificate studio.example expires in 12 days.", link: null }, { level: "warn", code: "runs_failed", message: "2 agent runs failed in the last day.", link: null }],
      queues: [queue("email", "Email", 1), queue("channels", "Messaging channels"), queue("webhooks", "Bot app deliveries")] }, now),
    make({ id: "c", seed: 33, name: "Community", url: "https://community.example/", state: "critical", version: "1.1.0", busy: 900, disk: 1.6, ms: 131, up: 3, mem: 890, data: 230, key: "file", cert: 54, people: 212, failed: 5, errors: 4, bad: (i) => (i > 200 && i < 214 ? 5 : i > 260 && i < 263 ? 3 : 0),
      alerts: [{ level: "critical", code: "disk_low", message: "Only 1.6 GB of disk is free.", link: null }, { level: "critical", code: "queue_stuck", message: "Email: something has waited 3 hours to go out.", link: null }, { level: "warn", code: "queue_failed", message: "Email: 7 failed in the last day.", link: null }],
      queues: [queue("email", "Email", 31, 7, now - 3 * HOUR), queue("channels", "Messaging channels", 4), queue("webhooks", "Bot app deliveries")] }, now),
  ];
}

const upkeep = (install, version, more) => ({ version, install, restart: { possible: true, by: install }, update: { check_on: true, checked_at: Date.now() - 5 * HOUR, latest: "1.1.0", newer: false, url: null, steps: [], automatic: false }, ...more });
const UPKEEP = {
  a: () => upkeep("homebrew", "1.1.0", { needs: [] }),
  b: () => upkeep("homebrew", "1.0.7", { update: { check_on: true, checked_at: Date.now() - 5 * HOUR, latest: "1.1.0", newer: true, url: "https://github.com/", steps: ["brew update", "brew upgrade blastfurnace", "brew services restart blastfurnace"], automatic: false } }),
  c: () => upkeep("other", "1.1.0", { needs: [{ feature: "polls.ranked", version: 1, release: "1.2.0" }], restart: { possible: false, why: "Nothing on this machine would start the server again, so it isn't stopped from here.", by_hand: "Stop the server and start it again where it runs" } }),
};

const team = (id, name, o) => ({ id, name, url: id === "main" ? "https://foundry.example" : `https://${id}.foundry.example`, main: id === "main", state: "running", reason: null, health: "ok", people: 0, database_bytes: 0, data_bytes: 0, memory_bytes: 0, listed: true, needs_admin: false, forward_to: null, next_backup: null,
  can: id === "main" ? ["backup"] : ["backup", "pause", "resume", "restart", "listed"], ...o, backup: { at: Date.now() - 7 * HOUR, ok: true, checked: true, error: null, running: false, ...o.backup } });
const TEAMS = () => ({ address: { needed: false, help: "Leave it empty for an address under this server's own." }, backups: { folder: "/var/backups/blastfurnace", key_on_same_disk: false }, memory: { each_bytes: .06 * GB }, teams: [
  team("main", "Foundry", { people: 46, database_bytes: 18.3 * GB, memory_bytes: .33 * GB }),
  team("bellows", "Bellows Design", { people: 12, database_bytes: 2.1 * GB, memory_bytes: .12 * GB }),
  team("anvil", "Anvil Repairs", { people: 7, database_bytes: .4 * GB, memory_bytes: .08 * GB, health: "warn", hidden: true, backup: { ok: false, error: "the backup disk is full" } }),
  team("archive", "Old Harbour project", { state: "paused", health: null, people: null, database_bytes: null, memory_bytes: null, backup: { at: Date.now() - 21 * DAY } }),
] });

const ACCESS = {
  areas: [{ id: "calendar", name: "Calendars", about: "Calendars and booking rooms." }, { id: "support", name: "Support", about: "The support desk and its user forum." }, { id: "community", name: "Communities", about: "Public community workspaces." }],
  presets: [{ id: "support_staff", name: "Support staff", about: "The calendar, the support desk and the communities, and nothing of the development work.", areas: ["calendar", "support", "community"] }],
};
const PEOPLE = [["aiko", "Aiko Mori", { admin: true }], ["ben", "Ben Okafor", {}], ["chitose", "Chitose Arai", { areas: ["calendar", "support", "community"] }], ["dana", "Dana Whitlock", { areas: ["support"] }], ["emil", "Emil Sand", {}], ["furnace-helper", "Build helper", { agent: true }], ["grace", "Grace Lindqvist", { disabled: true }], ["server-admin", "Hana Sato", { admin: true, hidden: true }]]
  .map(([handle, name, o]) => ({ id: `p_${handle}`, handle, name, admin: false, agent: false, disabled: false, areas: null, limited_by: null, limited_at: null, ...o }));

function tests(s) {
  const c = (id, group, label, outcome, value, detail) => ({ id, group, label, outcome, value, ...(detail && { detail }) });
  const days = s.doc.network.certificates[0].days_left;
  return [
    c("address", "Connection", "The address is found", "pass", "192.0.2.10 in 4 ms"),
    c("connect", "Connection", "The server takes connections", "pass", `${Math.round(s.ms / 3)} ms`),
    c("encryption", "Connection", "Encryption", "pass", "TLS 1.3, post-quantum (X25519MLKEM768)"),
    c("certificate", "Connection", "Certificate", days < 21 ? "warn" : "pass", `trusted, ${days} days left`, days < 21 && "Automatic renewal usually happens before this. Check that it works."),
    c("answers", "Connection", "Blastfurnace answers", "pass", `version ${s.doc.server.version}`),
    c("key", "Access", "The admin key works", "pass", "accepted"),
    c("strangers", "Access", "Strangers are kept out", "pass", "refused without a key"),
    c("clock", "Access", "Clocks agree", "pass", "0 s apart"),
    ...s.doc.alerts.filter((a) => a.level !== "ok" && !a.code.startsWith("certificate")).map((a) => c(`alert-${a.code}`, "Health", a.code.replaceAll("_", " ").replace(/^./, (x) => x.toUpperCase()), a.level === "critical" ? "fail" : "warn", "", a.message)),
    c("health", "Health", "The server's own checks", "pass", s.state === "ok" ? "24 of 24 are fine" : "22 of 24 are fine"),
    c("latency", "Speed", "Answer time", "pass", `${s.ms} ms usual, ${s.ms * 3} ms slowest of 20`),
    c("together", "Speed", "Ten questions at once", "pass", `all answered in ${s.ms * 2} ms`),
    c("database", "Speed", "Database reads", "pass", `a week of history in ${s.ms * 2} ms`),
    c("message", "Messages", "Write a message and read it back", "pass", `${s.ms * 4} ms there and back`),
  ];
}

const SETTINGS = [
  { key: "name", label: "Server name", group: "Server", kind: "text", value: "Sample", default: "Blastfurnace", help: "Shown to people signing in.", restart: true },
  { key: "hidden", label: "Hidden server", group: "Server", kind: "bool", value: false, default: false, help: "On: the server isn't announced or listed anywhere. People need its address or an invite.", restart: false, confirm: { true: "Anyone who has the address already still reaches the sign-in." } },
  { key: "registration", label: "New accounts", group: "Server", kind: "choice", options: [{ value: "invite", label: "With an invite" }, { value: "open", label: "Anyone" }], value: "invite", default: "invite", help: "Who can create an account.", restart: false,
    confirm: { open: "Whoever can reach this server can then make an account, without an invite or your OK, and see who is here. They can read and join “General” and “Website”." } },
  { key: "dashboard_page", label: "Dashboard page", group: "Server", kind: "bool", value: true, default: true, help: "The page at /dashboard.", restart: false },
  { key: "digest_hour", label: "Digest hour", group: "Server", kind: "number", value: 7, default: 9, min: 0, max: 23, step: 1, restart: false },
  { key: "sign_in_attempts", label: "Sign-in attempts per address, per 5 minutes", group: "Limits", kind: "number", value: 20, default: 20, min: 1, max: 10000, step: 1, restart: false },
];

// A few of each, as a server lists them.
const TRANSLATE = { provider: "", model: "", endpoint: "", has_key: false, uses: { on: true, provider: "anthropic", model: "claude-haiku-4-5", local: false }, providers: {
  subscriptions: [{ id: "claude-code", name: "Claude Code", key: false }], local: [{ id: "custom", name: "OpenAI-compatible server", key: "optional" }],
  api_keys: [{ id: "openai", name: "OpenAI", key: true }, { id: "anthropic", name: "Anthropic (Claude)", key: true }, { id: "google", name: "Google (Gemini)", key: true }] } };
const channel = (kind, name, config, more) => ({ kind, name, configured: Boolean(config), ...(config && { enabled: true, config, secrets_set: [], error: null }), ...more });
const CHANNELS = [channel("sms", "SMS", { api_send: true, countries: ["+1", "+44"] }), channel("ntt_cpaas", "SMS (NTT CPaaS, urgent alerts)"), channel("vonage", "SMS (Vonage, texts from apps)"), channel("plivo", "SMS (Plivo, texts from apps)"), channel("aws_sms", "SMS (Amazon, texts from apps)"),
  channel("solapi", "SMS (SOLAPI, Korea, texts from apps)", { api_key: "sample", from: "+8225550100", api_send: true, countries: ["+82"], opt_out: "provider" }, { secrets_set: ["api_secret"] })];

export function sampleApp(tell) {
  const list = all(Date.now());
  const one = (id) => list.find((s) => s.id === id);
  for (const s of list) s.upkeep = UPKEEP[s.id]();
  one("a").teams = TEAMS();
  for (const id of ["a", "c"]) Object.assign(one(id), { limits: true, translate: true, repeats: true, sms: true });
  const translate = structuredClone(TRANSLATE), channels = structuredClone(CHANNELS);
  const folk = structuredClone(PEOPLE);
  const settings = structuredClone(SETTINGS);
  const pause = (ms) => new Promise((ok) => setTimeout(ok, ms));
  const no = () => { throw new Error("Not with the sample servers."); };
  const calls = {
    servers: () => structuredClone(list),
    refresh: () => tell("changed"),
    has_test_token: () => true,
    set_muted: ({ id, muted }) => { one(id).muted = muted; tell("changed"); },
    run_tests: async ({ id }) => {
      const at = Date.now(), checks = tests(one(id));
      for (const check of checks) { await pause(130); tell("check", { server: id, check }); }
      return (one(id).report = { at, took_ms: Date.now() - at, checks });
    },
    logs: ({ id, level }) => {
      const now = Date.now();
      const l = [["info", "server", "Blastfurnace server on https://0.0.0.0:8640"], ["info", "backup", "Backup made: 1 file, 18 GB"], ["warn", "channels", "A channel answered slowly (4.1 s)"], ["info", "federation", "Synced 3 spaces with partner.example"]];
      if (id === "c") l.push(["error", "email", "The mail server refused the connection; trying again in 15 minutes"], ["error", "storage", "Little disk space is left (1.6 GB)"]);
      const keep = { info: ["info", "warn", "error"], warn: ["warn", "error"], error: ["error"] }[level];
      return l.map(([level, target, message], i) => ({ at: now - (l.length - i) * 640_000, level, target, message })).filter((x) => keep.includes(x.level));
    },
    settings: () => structuredClone({ settings }),
    set_setting: ({ key, value }) => { const f = settings.find((x) => x.key === key); f.value = value; return { restart_needed: f.restart }; },
    restore_setting: ({ key }) => { const f = settings.find((x) => x.key === key); f.value = f.default; return { restart_needed: f.restart, warnings: [] }; },
    check_update: async ({ id }) => { await pause(500); const u = one(id).upkeep; u.update.checked_at = Date.now(); return structuredClone(u); },
    new_team: ({ name, address }) => {
      const t = team(`team${one("a").teams.teams.length}`, name, { needs_admin: true, backup: { at: null, ok: null } });
      if (address) t.url = address.includes("://") ? address : `https://${address}`;
      one("a").teams.teams.push(t);
      return { team: structuredClone(t), setup_link: `${t.url}/join/sample-link`, app_link: null, days: 7 };
    },
    list_team: ({ team: id, listed }) => { one("a").teams.teams.find((x) => x.id === id).listed = listed; tell("changed"); return { ok: true }; },
    team_do: async ({ team: id, act }) => {
      const t = one("a").teams.teams.find((x) => x.id === id);
      if (act === "setup-link") return { setup_link: `${t.url}/join/sample-link`, days: 7 };
      if (act === "pause") Object.assign(t, { state: "paused", health: null, people: null });
      if (act === "resume" || act === "restart") Object.assign(t, { state: "running", health: "ok", people: t.people ?? 5, database_bytes: t.database_bytes ?? .9 * GB, memory_bytes: t.memory_bytes ?? .06 * GB });
      if (act === "backup") {
        t.backup.running = true;
        setTimeout(() => { t.backup = { at: Date.now(), ok: true, checked: true, error: null, running: false }; tell("changed"); }, 1500);
      }
      tell("changed");
      return { ok: true };
    },
    access: () => structuredClone(ACCESS),
    members: ({ q }) => { const l = folk.filter((m) => `${m.handle} ${m.name}`.toLowerCase().includes(q.toLowerCase())); return structuredClone({ members: l, total: l.length, next: null }); },
    set_access: ({ member, areas, leave }) => {
      const m = folk.find((x) => x.id === member);
      if (!m.areas && !leave) return { confirm: { code: "in_other_spaces", can_leave: m.handle !== "emil", spaces: [{ id: "s1", name: "Engine", kind: "team", blocked: null }, { id: "s2", name: "Website", kind: "team", blocked: m.handle === "emil" ? "only_owner" : null }] } };
      m.areas = areas;
      return { id: m.id, areas, left: [] };
    },
    invite: ({ areas }) => ({ code: "sample-invite", expires_in_days: 7, areas }),
    pause_repeats: ({ member }) => ({ account: member, paused: member === "p_ben" ? 2 : 0 }),
    translate_ai: () => structuredClone(translate),
    set_translate_ai: ({ ai }) => {
      const { key, ...rest } = ai;
      Object.assign(translate, rest, { has_key: Boolean(key), uses: ai.provider ? { on: ai.provider !== "off", provider: ai.provider, model: ai.model, local: ai.provider === "custom" } : TRANSLATE.uses });
    },
    channels: () => structuredClone(channels),
    set_channel: ({ kind, values }) => {
      const c = channels.find((x) => x.kind === kind), { enabled, ...config } = values;
      const secrets = ["api_secret", "auth_token", "secret_access_key"].filter((k) => delete config[k] && values[k]);
      if (!config.countries) delete config.countries;
      Object.assign(c, { configured: true, enabled, error: null, config: { ...c.config, ...config }, secrets_set: [...new Set([...(c.secrets_set || []), ...secrets])] });
    },
    open_release: no,
    add_server: no, replace_key: no, remove_server: no, set_test_token: no, open_dashboard: no,
  };
  return { call: async (name, args) => calls[name](args) };
}
