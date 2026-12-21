#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception
//
// The records that go with a release, made on this machine from what cargo
// and git say. Nothing is sent anywhere and nothing is installed.
//
//   node scripts/release-records.mjs sbom TARGET OUT.cdx.json
//       What the server and the command line client are made of on TARGET:
//       a CycloneDX 1.6 list of every crate, its version, licence and the
//       checksum Cargo.lock holds it to, and what needs what.
//   node scripts/release-records.mjs provenance TAG OUT.json FILE...
//       Where the files came from: an in-toto statement with SLSA 1.0
//       provenance (the commit, the tag, the toolchain, the machine's kind).
//   node scripts/release-records.mjs check PROVENANCE.json
//       Whether the files beside it are the ones it names.
//
// The same commit gives the same sbom each time.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync, existsSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const PROGRAMS = ["blastfurnace-server", "blastfurnace-cli"];
const HOME = "https://github.com/richardnorthcott/blastfurnace";

const out = (cmd, args) => execFileSync(cmd, args, { cwd: ROOT, encoding: "utf8", maxBuffer: 1 << 28 }).trim();
const sha256 = (b) => createHash("sha256").update(b).digest("hex");
const write = (file, v) => writeFileSync(file, `${JSON.stringify(v, null, 2)}\n`);
const version = () => /\[workspace\.package\][^[]*?\nversion *= *"([^"]+)"/.exec(readFileSync(join(ROOT, "Cargo.toml"), "utf8"))[1];

// Cargo.lock's checksums: "name version" to hex.
function checksums() {
  const sums = new Map();
  for (const p of readFileSync(join(ROOT, "Cargo.lock"), "utf8").split("[[package]]").slice(1)) {
    const f = (k) => new RegExp(`^${k} = "([^"]*)"`, "m").exec(p)?.[1];
    if (f("checksum")) sums.set(`${f("name")} ${f("version")}`, f("checksum"));
  }
  return sums;
}

function sbom(target) {
  const meta = JSON.parse(out("cargo", ["metadata", "--locked", "--format-version", "1", "--filter-platform", target]));
  const pkgs = new Map(meta.packages.map((p) => [p.id, p]));
  const nodes = new Map(meta.resolve.nodes.map((n) => [n.id, n]));
  const roots = PROGRAMS.map((name) => meta.packages.find((p) => p.name === name && !p.source).id);
  // What ends up in the programs, and what only helps to build them
  // (build scripts and macros). Tests' dependencies are in neither.
  const linked = new Set(), helps = new Set();
  const isMacro = (id) => pkgs.get(id).targets.some((t) => t.kind.includes("proc-macro"));
  const walk = (id, into) => {
    if (into.has(id)) return;
    into.add(id);
    for (const d of nodes.get(id).deps) {
      for (const { kind } of d.dep_kinds) {
        if (kind === "dev") continue;
        walk(d.pkg, kind === "build" || isMacro(d.pkg) ? helps : into);
      }
    }
  };
  roots.forEach((id) => walk(id, linked));
  const all = [...new Set([...linked, ...helps])];
  const sums = checksums();
  // Ours aren't on crates.io: they are this repository.
  const purl = (p) => (p.source
    ? `pkg:cargo/${encodeURIComponent(p.name)}@${encodeURIComponent(p.version)}`
    : `pkg:github/richardnorthcott/blastfurnace@v${p.version}#crates/${p.name}`);
  const part = (id) => {
    const p = pkgs.get(id), sum = sums.get(`${p.name} ${p.version}`);
    return {
      type: roots.includes(id) ? "application" : "library",
      "bom-ref": purl(p), name: p.name, version: p.version,
      ...(p.description && { description: p.description.trim().replace(/\s+/g, " ") }),
      scope: linked.has(id) ? "required" : "excluded",
      ...(sum && { hashes: [{ alg: "SHA-256", content: sum }] }),
      // "MIT/Apache-2.0" is how crates wrote OR before SPDX expressions.
      ...(p.license && { licenses: [{ expression: p.license.replace(/ *\/ */g, " OR ") }] }),
      purl: purl(p),
      ...(p.repository && { externalReferences: [{ type: "vcs", url: p.repository }] }),
      ...(p.links && { properties: [{ name: "cargo:links", value: p.links }] }),
    };
  };
  const by = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
  const components = all.map(part).sort((a, b) => by(a["bom-ref"], b["bom-ref"]));
  const v = version(), ref = `blastfurnace@${v}`;
  const dependencies = [
    { ref, dependsOn: roots.map((id) => purl(pkgs.get(id))).sort() },
    ...all.map((id) => ({
      ref: purl(pkgs.get(id)),
      dependsOn: [...new Set(nodes.get(id).deps.filter((d) => d.dep_kinds.some((k) => k.kind !== "dev")).map((d) => purl(pkgs.get(d.pkg))))].sort(),
    })).sort((a, b) => by(a.ref, b.ref)),
  ];
  const id = sha256(JSON.stringify([target, components, dependencies]));
  return {
    $schema: "http://cyclonedx.org/schema/bom-1.6.schema.json", bomFormat: "CycloneDX", specVersion: "1.6",
    serialNumber: `urn:uuid:${id.slice(0, 8)}-${id.slice(8, 12)}-8${id.slice(13, 16)}-a${id.slice(17, 20)}-${id.slice(20, 32)}`,
    version: 1,
    metadata: {
      timestamp: new Date(1000 * out("git", ["log", "-1", "--format=%ct"])).toISOString(),
      component: {
        type: "application", "bom-ref": ref, name: "blastfurnace", version: v,
        licenses: [{ expression: "AGPL-3.0-or-later AND GPL-3.0-or-later" }],
        externalReferences: [{ type: "vcs", url: HOME }],
      },
      properties: [{ name: "blastfurnace:target", value: target }, { name: "blastfurnace:commit", value: out("git", ["rev-parse", "HEAD"]) }],
    },
    components, dependencies,
  };
}

function provenance(tag, files) {
  const commit = out("git", ["rev-parse", "HEAD"]);
  if (out("git", ["status", "--porcelain", "--untracked-files=no"])) throw new Error("the working tree has changes: these files don't come from a commit");
  if (out("git", ["rev-parse", `${tag}^{commit}`]) !== commit) throw new Error(`${tag} isn't the commit that is checked out`);
  const host = /host: (.*)/.exec(out("rustc", ["-vV"]))[1];
  return {
    _type: "https://in-toto.io/Statement/v1",
    subject: files.map((f) => ({ name: basename(f), digest: { sha256: sha256(readFileSync(f)) } })),
    predicateType: "https://slsa.dev/provenance/v1",
    predicate: {
      buildDefinition: {
        buildType: `${HOME}/blob/${tag}/docs/RELEASING.md#making-a-release`,
        externalParameters: { repository: HOME, ref: `refs/tags/${tag}`, script: "scripts/release.sh" },
        internalParameters: { rustc: out("rustc", ["-V"]), cargo: out("cargo", ["-V"]), host },
        resolvedDependencies: [
          { uri: `git+${HOME}@refs/tags/${tag}`, digest: { gitCommit: commit } },
          { name: "Cargo.lock", digest: { sha256: sha256(readFileSync(join(ROOT, "Cargo.lock"))) } },
        ],
      },
      // A maintainer's own computer: nobody else vouches for the build. The
      // signature beside this says which maintainer.
      runDetails: {
        builder: { id: `${HOME}/blob/main/docs/RELEASING.md#where-releases-are-built` },
        metadata: { finishedOn: new Date().toISOString().replace(/\.\d+Z$/, "Z") },
      },
    },
  };
}

function check(file) {
  const s = JSON.parse(readFileSync(file, "utf8"));
  let bad = 0, seen = 0;
  for (const { name, digest } of s.subject) {
    const at = join(dirname(file), basename(name));
    if (!existsSync(at)) { console.log(`not here: ${name}`); continue; }
    seen++;
    const ok = sha256(readFileSync(at)) === digest.sha256;
    if (!ok) bad++;
    console.log(`${ok ? "ok" : "DIFFERENT"}: ${name}`);
  }
  const from = s.predicate.buildDefinition.resolvedDependencies[0];
  console.log(`built from ${from.uri} (${from.digest.gitCommit})`);
  if (bad || !seen) process.exit(1);
}

const [what, a, b, ...rest] = process.argv.slice(2);
try {
  if (what === "sbom" && a && b) write(b, sbom(a));
  else if (what === "provenance" && a && b && rest.length) write(b, provenance(a, rest));
  else if (what === "check" && a) check(a);
  else { console.error("usage: release-records.mjs sbom TARGET OUT | provenance TAG OUT FILE... | check PROVENANCE"); process.exit(2); }
} catch (e) { console.error(`release-records: ${e.message}`); process.exit(1); }
