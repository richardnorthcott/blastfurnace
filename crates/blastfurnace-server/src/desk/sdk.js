/* SPDX-FileCopyrightText: 2026 Enfour, Inc.
   SPDX-License-Identifier: AGPL-3.0-or-later

   A small client for The Counter's public API, with no dependencies.
   See docs/COUNTER-SDK.md.

     const desk = new BlastfurnaceCounter({ server: "https://furnace.example.com", slug: "{{SLUG}}" });
     const t = await desk.openTicket({ email, subject, body });
     await desk.reply(t.token, "One more thing…");
*/
(function (root) {
  "use strict";
  function BlastfurnaceCounter(o) {
    o = o || {};
    this.server = String(o.server || "").replace(/\/+$/, "");
    this.slug = o.slug || "{{SLUG}}";
    this.api = this.server + "/v1/public/desk/" + encodeURIComponent(this.slug);
  }
  var P = BlastfurnaceCounter.prototype;

  P._call = function (method, path, body, headers) {
    var h = Object.assign({}, headers || {});
    if (body !== undefined) h["content-type"] = "application/json";
    return fetch(this.api + path, {
      method: method, headers: h, credentials: "omit",
      body: body === undefined ? undefined : JSON.stringify(body)
    }).then(function (r) {
      return r.json().catch(function () { return {}; }).then(function (d) {
        if (!r.ok) { var e = new Error(d.error || r.statusText); e.status = r.status; throw e; }
        return d;
      });
    });
  };

  function zeros(bytes) {
    var n = 0;
    for (var i = 0; i < bytes.length; i++) {
      if (bytes[i] === 0) { n += 8; continue; }
      return n + Math.clz32(bytes[i]) - 24;
    }
    return n;
  }

  /* A proof-of-work stamp for one write: {stamp, nonce}. */
  P.stamp = async function () {
    var s = await this._call("GET", "/stamp");
    var enc = new TextEncoder();
    for (var i = 0; ; i++) {
      var h = new Uint8Array(await crypto.subtle.digest("SHA-256", enc.encode(s.stamp + ":" + i)));
      if (zeros(h) >= s.bits) return { stamp: s.stamp, nonce: String(i) };
    }
  };

  P.info = function () { return this._call("GET", ""); };

  /* {name?, email, kind?, subject, body, public?} -> {number, token, follow, public, review} */
  P.openTicket = async function (t) { return this._call("POST", "/tickets", Object.assign({}, t, await this.stamp())); };
  P.ticket = function (token) { return this._call("GET", "/ticket", undefined, { "x-counter-token": token }); };
  P.reply = async function (token, body) {
    return this._call("POST", "/ticket", Object.assign({ body: body }, await this.stamp()), { "x-counter-token": token });
  };

  /* Mails the customer a link (…#c=<customer token>) to all their tickets. */
  P.requestLink = async function (email) { return this._call("POST", "/link", Object.assign({ email: email }, await this.stamp())); };
  P.myTickets = function (customer) { return this._call("GET", "/mine", undefined, { "x-counter-customer": customer }); };

  /* {q?, kind?, sort?: "recent"|"votes", number?} */
  P.forum = function (q) {
    var p = new URLSearchParams();
    q = q || {};
    for (var k in q) if (q[k] !== undefined && q[k] !== null) p.set(k, q[k]);
    var s = p.toString();
    return this._call("GET", "/forum" + (s ? "?" + s : ""));
  };
  P.topic = function (number) { return this.forum({ number: number }); };
  /* {name?, email, kind: "question"|"suggestion", subject, body} */
  P.startTopic = async function (t) { return this._call("POST", "/forum", Object.assign({}, t, await this.stamp())); };
  P.vote = async function (number, up, customer) {
    return this._call("POST", "/forum/vote", Object.assign({ number: number, up: up !== false }, await this.stamp()),
      customer ? { "x-counter-customer": customer } : {});
  };

  /* The customer's picture: {use: "none"|"upload"|"gravatar", avatar}. */
  P.picture = function (token) { return this._call("GET", "/picture", undefined, { "x-counter-token": token }); };
  /* use "none", "gravatar" (fetched by the desk's server), or "upload" with base64 data. */
  P.setPicture = async function (token, use, data) {
    return this._call("POST", "/picture", Object.assign({ use: use, data: data }, await this.stamp()), { "x-counter-token": token });
  };

  if (typeof module === "object" && module.exports) module.exports = BlastfurnaceCounter;
  else root.BlastfurnaceCounter = BlastfurnaceCounter;
})(typeof self !== "undefined" ? self : this);
