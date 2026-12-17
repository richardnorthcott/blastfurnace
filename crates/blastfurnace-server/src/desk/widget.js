/* SPDX-FileCopyrightText: 2026 Enfour, Inc.
   SPDX-License-Identifier: AGPL-3.0-or-later

   The Counter's widget. A site embeds it with one tag:
     <script src="https://furnace.example.com/desk/SLUG/widget.js" async></script>
   It adds a button that opens the desk's page in a frame. No cookies, no
   third-party code; it talks to the frame only by postMessage, checking
   both the sender's window and origin. */
(function () {
  "use strict";
  var script = document.currentScript;
  if (!script || window.BlastfurnaceCounterWidget) return;
  var KEY = "blastfurnace-counter";
  var base = new URL(script.src).origin;
  var slug = "{{SLUG}}";
  var origins = {{ORIGINS}};
  if (origins.indexOf(location.origin) < 0) {
    if (window.console) console.warn("Blastfurnace Counter: " + location.origin + " may not embed this desk; a space admin adds it to widget_origins.");
    return;
  }
  var label = script.getAttribute("data-label") || "Help";
  var side = script.getAttribute("data-position") === "left" ? "left" : "right";
  var wrap = null, frame = null, ready = false, pending = null;

  function css(el, styles) { for (var k in styles) el.style[k] = styles[k]; return el; }

  function send(m) {
    if (!frame || !frame.contentWindow) return;
    m.type = KEY;
    frame.contentWindow.postMessage(m, base);
  }

  function build() {
    wrap = css(document.createElement("div"), {
      position: "fixed", bottom: "84px", width: "min(420px, calc(100vw - 32px))",
      height: "min(640px, calc(100vh - 120px))", zIndex: "2147483000", display: "none",
      borderRadius: "14px", overflow: "hidden", boxShadow: "0 12px 40px rgba(0,0,0,.28)", background: "#fff"
    });
    wrap.style[side] = "16px";
    frame = css(document.createElement("iframe"), { width: "100%", height: "100%", border: "0", display: "block" });
    frame.title = label;
    frame.setAttribute("sandbox", "allow-scripts allow-same-origin allow-forms");
    frame.setAttribute("referrerpolicy", "no-referrer");
    frame.setAttribute("allow", "");
    frame.src = base + "/desk/" + encodeURIComponent(slug) + "?embed=1#o=" + encodeURIComponent(location.origin);
    wrap.appendChild(frame);
    document.body.appendChild(wrap);
  }

  function open(o) {
    o = o || {};
    if (!wrap) build();
    wrap.style.display = "block";
    pending = { cmd: "open", tab: o.tab || "ask", q: o.q, prefill: o.prefill };
    if (ready) { send(pending); pending = null; }
  }

  function close() { if (wrap) wrap.style.display = "none"; }

  window.addEventListener("message", function (e) {
    if (!frame || e.source !== frame.contentWindow || e.origin !== base) return;
    var d = e.data;
    if (!d || d.type !== KEY) return;
    if (d.event === "ready") {
      ready = true;
      if (pending) { send(pending); pending = null; }
    } else if (d.event === "close") {
      close();
    } else if (d.event === "ticket" && typeof d.number === "number") {
      window.dispatchEvent(new CustomEvent("blastfurnace-counter:ticket", { detail: { number: d.number } }));
    }
  });

  window.BlastfurnaceCounterWidget = { open: open, close: close };

  function button() {
    if (script.getAttribute("data-button") === "none") return;
    var b = css(document.createElement("button"), {
      position: "fixed", bottom: "20px", zIndex: "2147483000", padding: "12px 18px",
      borderRadius: "999px", border: "0", background: "#e8762c", color: "#fff",
      font: "600 15px/1 -apple-system, system-ui, sans-serif", cursor: "pointer",
      boxShadow: "0 6px 20px rgba(0,0,0,.2)"
    });
    b.style[side] = "16px";
    b.type = "button";
    b.textContent = label;
    b.addEventListener("click", function () {
      if (wrap && wrap.style.display === "block") close(); else open();
    });
    document.body.appendChild(b);
  }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", button);
  else button();
})();
