// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

// The browser's device key and event signing, through blastfurnace.wasm.
//
// The secret half of the key never leaves this browser. It is kept in
// IndexedDB encrypted with an AES-GCM key that the browser itself holds as
// non-extractable, so the stored bytes are useless when copied off the disk.

let wasm;

async function load() {
  if (wasm) return wasm;
  const imports = {
    env: {
      random_fill(ptr, len) {
        crypto.getRandomValues(new Uint8Array(wasm.exports.memory.buffer, ptr, len));
      },
    },
  };
  const res = await fetch("/web/blastfurnace.wasm");
  if (!res.ok) throw new Error(await res.text());
  const { instance } = await WebAssembly.instantiate(await res.arrayBuffer(), imports);
  wasm = instance;
  return wasm;
}

function call(req) {
  const enc = new TextEncoder().encode(JSON.stringify(req));
  const p = wasm.exports.bf_alloc(enc.length);
  new Uint8Array(wasm.exports.memory.buffer, p, enc.length).set(enc);
  const out = wasm.exports.bf_call(p, enc.length);
  const bytes = new Uint8Array(wasm.exports.memory.buffer, out, wasm.exports.bf_out_len());
  const v = JSON.parse(new TextDecoder().decode(bytes));
  if (v && v.error) {
    // The page is newer than the module beside it.
    if (/^unknown (variant|fn|id prefix)/.test(v.error)) throw new Error("This server's signing module is older than its web page. Ask its admin to run scripts/build-web.sh.");
    throw new Error(v.error);
  }
  return v;
}

// --- storage ---------------------------------------------------------------

function db() {
  return new Promise((ok, fail) => {
    const r = indexedDB.open("blastfurnace", 1);
    r.onupgradeneeded = () => r.result.createObjectStore("kv");
    r.onsuccess = () => ok(r.result);
    r.onerror = () => fail(r.error);
  });
}

async function kv(mode, f) {
  const d = await db();
  return new Promise((ok, fail) => {
    const t = d.transaction("kv", mode);
    const r = f(t.objectStore("kv"));
    t.oncomplete = () => ok(r && r.result);
    t.onerror = () => fail(t.error);
  });
}
const get = (k) => kv("readonly", (s) => s.get(k));
const put = (k, v) => kv("readwrite", (s) => s.put(v, k));
const del = (k) => kv("readwrite", (s) => s.delete(k));

async function wrapKey() {
  let k = await get("wrap");
  if (!k) {
    k = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"]);
    await put("wrap", k);
  }
  return k;
}

async function saveSecret(secret) {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const ct = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, await wrapKey(), new TextEncoder().encode(secret));
  await put("device", { iv, ct });
}

async function loadSecret() {
  const d = await get("device");
  if (!d) return null;
  const pt = await crypto.subtle.decrypt({ name: "AES-GCM", iv: d.iv }, await wrapKey(), d.ct);
  return new TextDecoder().decode(pt);
}

// --- the device --------------------------------------------------------------

export const Device = {
  // The key for this browser, made on first use.
  async key() {
    await load();
    let secret = await loadSecret();
    if (!secret) {
      secret = call({ fn: "generate" }).secret;
      await saveSecret(secret);
    }
    return { secret, ...call({ fn: "public", secret }) };
  },

  async session() {
    return (await get("session")) || null;
  },
  async setSession(s) {
    await put("session", s);
  },

  // Forget the session and the key: signing in again makes a new device.
  async forget() {
    await del("session");
    await del("device");
  },

  // A signed event, ready for POST /v1/events.
  async sign(space, author, op) {
    const k = await this.key();
    return call({ fn: "sign", secret: k.secret, event: { space, author, ts: Date.now(), op } });
  },

  async newId(prefix) {
    await load();
    return call({ fn: "new_id", prefix }).id;
  },
};

// Passkeys and security keys (WebAuthn) as the second factor: turns the
// server's options into what the browser takes, and the browser's answer
// into base64url JSON for the server.
const b64u = {
  dec: (s) => Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0)),
  enc: (b) => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, ""),
};
const creds = (list) => (list || []).map((c) => ({ ...c, id: b64u.dec(c.id) }));

export const Passkey = {
  available: () => !!window.PublicKeyCredential,

  // Answers `navigator.credentials.get` for options from /v1/passkeys/options.
  async get(o) {
    const c = await navigator.credentials.get({ publicKey: { ...o, challenge: b64u.dec(o.challenge), allowCredentials: creds(o.allowCredentials) } });
    return {
      id: b64u.enc(c.rawId), clientDataJSON: b64u.enc(c.response.clientDataJSON),
      authenticatorData: b64u.enc(c.response.authenticatorData), signature: b64u.enc(c.response.signature),
    };
  },

  // Answers `navigator.credentials.create` for options from
  // /v1/passkeys/register/options.
  async create(o) {
    const c = await navigator.credentials.create({
      publicKey: { ...o, challenge: b64u.dec(o.challenge), user: { ...o.user, id: b64u.dec(o.user.id) }, excludeCredentials: creds(o.excludeCredentials) },
    });
    return { id: b64u.enc(c.rawId), clientDataJSON: b64u.enc(c.response.clientDataJSON), attestationObject: b64u.enc(c.response.attestationObject) };
  },
};

// The second factor, when the server asks for one (`mfa_required`):
// a passkey if the browser has one for the account, else a typed code.
// `options` fetches passkey options; answers {passkey} or {code}, or null.
export async function secondFactor(options) {
  if (Passkey.available()) {
    try {
      const o = await options();
      if (o.allowCredentials?.length) return { passkey: await Passkey.get(o) };
    } catch { /* no passkey here, or the person cancelled: ask for a code */ }
  }
  const code = window.prompt("Enter the code from your authenticator app (or a recovery code).");
  return code ? { code: code.trim() } : null;
}
