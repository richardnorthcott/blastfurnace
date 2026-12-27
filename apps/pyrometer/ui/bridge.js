// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

// Where the screens get their answers: the app around this page, or the
// sample servers. In a plain browser there are only the samples.
import { sampleApp } from "./samples.js";

const tauri = window.__TAURI__;
export const inApp = Boolean(tauri);

const app = tauri && {
  call: (name, args) => tauri.core.invoke(name, args),
  on: (event, f) => tauri.event.listen(event, (e) => f(e.payload)),
};

let samples = null;
export let sampling = !inApp;
const heard = [];
const theSamples = () => (samples ??= sampleApp((event, x) => { if (sampling) for (const [n, f] of heard) if (n === event) f(x); }));

export function setSampling(on) { sampling = on; }
export const call = (name, args = {}) => (sampling ? theSamples() : app).call(name, args);
export function on(event, f) {
  heard.push([event, f]);
  app?.on(event, (x) => { if (!sampling) f(x); });
}
