// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The team's skill library on this device (`skills`).
//!
//! Publishing reads a skill folder (refusing symbolic links, binary files
//! and anything over the limits) and proposes it for review. Syncing writes
//! the approved skills a person can see into `~/.claude/skills/<name>/`
//! (Claude Code) and `~/.agents/skills/<name>/` (Codex), after checking each
//! one's company signature and every file's hash. A manifest beside them,
//! `.blastfurnace-skills.json`, records what Blastfurnace wrote, so a sync
//! never overwrites or deletes a skill or file it didn't write, nor one
//! changed on this machine since.

use crate::Client;
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_proto::skill::{self, SkillStatement};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The manifest's file name, in each skills folder.
pub const MANIFEST: &str = ".blastfurnace-skills.json";

const T: Duration = Duration::from_secs(30);

// MARK: Reading a folder

/// The files of a skill folder, as text, checked: no symbolic links, no
/// binary files, within the limits, and a `SKILL.md` whose name is the
/// folder's. Hidden files (`.git`, `.DS_Store`, …) are left out.
pub fn read_folder(dir: &Path) -> Result<BTreeMap<String, String>> {
    let meta =
        std::fs::metadata(dir).with_context(|| format!("invalid: can't read {}", dir.display()))?;
    ensure!(meta.is_dir(), "invalid: {} isn't a folder", dir.display());
    let mut out = BTreeMap::new();
    let mut total = 0usize;
    fn walk(
        root: &Path,
        d: &Path,
        out: &mut BTreeMap<String, String>,
        total: &mut usize,
    ) -> Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(d)?.collect::<Result<_, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let p = e.path();
            let rel = p.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
            let ft = std::fs::symlink_metadata(&p)?.file_type();
            ensure!(
                !ft.is_symlink(),
                "invalid: {rel} is a symbolic link; a skill carries real files only"
            );
            if ft.is_dir() {
                walk(root, &p, out, total)?;
                continue;
            }
            ensure!(ft.is_file(), "invalid: {rel} isn't a plain file");
            let len = std::fs::metadata(&p)?.len() as usize;
            ensure!(
                len <= skill::MAX_FILE_BYTES,
                "invalid: {rel} is larger than {} KiB",
                skill::MAX_FILE_BYTES / 1024
            );
            *total += len;
            ensure!(
                *total <= skill::MAX_SKILL_BYTES && out.len() < skill::MAX_FILES,
                "invalid: the skill has more than {} files or {} KiB",
                skill::MAX_FILES,
                skill::MAX_SKILL_BYTES / 1024
            );
            let text = String::from_utf8(std::fs::read(&p)?).map_err(|_| {
                anyhow::anyhow!("invalid: {rel} isn't text; skills carry text files only")
            })?;
            skill::check_path(&rel)?;
            out.insert(rel, text);
        }
        Ok(())
    }
    walk(dir, dir, &mut out, &mut total)?;
    let checked = skill::check(&out)?;
    if let Some(folder) = dir.file_name().and_then(|n| n.to_str()) {
        ensure!(
            folder == checked.front.name,
            "invalid: the folder is called {folder} but SKILL.md names {}; Claude Code and Codex want them the same",
            checked.front.name
        );
    }
    Ok(out)
}

// MARK: Writing skills to disk

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Managed {
    pub skill: String,
    pub version: String,
    pub number: i64,
    pub digest: String,
    /// Each file Blastfurnace wrote, with the SHA-256 it wrote.
    pub files: BTreeMap<String, String>,
    pub synced_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Manifest {
    #[serde(default)]
    pub v: u32,
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub company: String,
    #[serde(default)]
    pub skills: BTreeMap<String, Managed>,
}

impl Manifest {
    pub fn load(dir: &Path) -> Result<Self> {
        let p = dir.join(MANIFEST);
        match std::fs::read_to_string(&p) {
            Ok(t) => serde_json::from_str(&t)
                .with_context(|| format!("invalid: {} is damaged", p.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        write_atomic(
            &dir.join(MANIFEST),
            &serde_json::to_string_pretty(self)?,
            false,
        )
    }
}

fn write_atomic(path: &Path, text: &str, exec: bool) -> Result<()> {
    let tmp = path.with_file_name(format!(
        ".{}.bf-tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file")
    ));
    std::fs::write(&tmp, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            &tmp,
            std::fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 }),
        )?;
    }
    #[cfg(not(unix))]
    let _ = exec;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Refuses to write through a symbolic link anywhere below `base`.
fn no_links_below(base: &Path, path: &Path) -> Result<()> {
    let rel = path.strip_prefix(base)?;
    let mut at = base.to_path_buf();
    for c in rel.components() {
        at.push(c);
        if let Ok(m) = std::fs::symlink_metadata(&at) {
            ensure!(
                !m.file_type().is_symlink(),
                "{} is a symbolic link",
                at.display()
            );
        }
    }
    Ok(())
}

fn local_hash(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|b| skill::sha256_hex(&b))
}

/// Files Blastfurnace wrote for a skill that were changed or removed here.
fn changed_here(dest: &Path, m: &Managed) -> Vec<String> {
    m.files
        .iter()
        .filter(|(p, h)| local_hash(&dest.join(p)).as_deref() != Some(h.as_str()))
        .map(|(p, _)| p.clone())
        .collect()
}

fn remove_empty_dirs(dest: &Path, rel: &str) {
    let mut p = dest.join(rel);
    while p.pop() && p.starts_with(dest) {
        if std::fs::remove_dir(&p).is_err() {
            break;
        }
    }
}

/// A skill as the server serves it, checked against its signature:
/// `(statement, files)`.
pub fn verified(v: &Value, company: &str) -> Result<(SkillStatement, BTreeMap<String, String>)> {
    let st: SkillStatement = serde_json::from_value(v["statement"].clone())
        .context("it has no signed statement (not approved)")?;
    st.verify(Some(company))?;
    ensure!(
        v["name"].as_str() == Some(st.name.as_str()),
        "the statement is for another skill"
    );
    let files: BTreeMap<String, String> =
        serde_json::from_value(v["files"].clone()).context("its files are missing")?;
    st.check_files(&files)?;
    Ok((st, files))
}

/// Writes `skills` (as the server serves them) into the skills folder
/// `dir`, following the manifest there. With `remove`, skills it wrote
/// that aren't in `skills` any more are taken away (when unchanged here).
pub fn apply(
    skills: &[Value],
    company: &str,
    server: &str,
    dir: &Path,
    dry_run: bool,
    remove: bool,
) -> Result<Value> {
    let mut man = Manifest::load(dir)?;
    if !man.company.is_empty() && man.company != company {
        bail!(
            "forbidden: {} holds skills from another company ({}); this server is {company}. Sync into another folder",
            dir.display(),
            man.company
        );
    }
    let (mut written, mut updated, mut unchanged, mut removed) = (vec![], vec![], vec![], vec![]);
    let (mut skipped, mut refused) = (vec![], vec![]);
    let mut seen = std::collections::BTreeSet::new();
    for v in skills {
        let name = v["name"].as_str().unwrap_or("").to_string();
        if skill::check_name(&name).is_err() {
            refused.push(json!({"name": name, "why": "bad skill name"}));
            continue;
        }
        seen.insert(name.clone());
        let (st, files) = match verified(v, company) {
            Ok(x) => x,
            Err(e) => {
                refused
                    .push(json!({"name": name, "why": format!("signature check failed: {e:#}")}));
                continue;
            }
        };
        let dest = dir.join(&name);
        if let Err(e) = no_links_below(dir, &dest) {
            skipped.push(json!({"name": name, "why": format!("{e}")}));
            continue;
        }
        let managed = man.skills.get(&name).cloned();
        let exists = std::fs::symlink_metadata(&dest).is_ok();
        let fresh = match &managed {
            None if exists => {
                skipped.push(json!({"name": name, "why": "a skill Blastfurnace didn't write is already there"}));
                continue;
            }
            None => true,
            Some(m) => {
                let changed = changed_here(&dest, m);
                if !changed.is_empty() && exists {
                    skipped.push(json!({"name": name, "why": format!("changed on this machine since the last sync: {}", changed.join(", "))}));
                    continue;
                }
                if m.digest == st.digest && changed.is_empty() {
                    unchanged.push(json!({"name": name, "number": st.number}));
                    continue;
                }
                false
            }
        };
        // A file here that Blastfurnace didn't write is never overwritten.
        let ours = managed.as_ref().map(|m| &m.files);
        let clash: Vec<&String> = files
            .keys()
            .filter(|p| ours.is_none_or(|o| !o.contains_key(*p)) && dest.join(p).exists())
            .collect();
        if !clash.is_empty() {
            skipped.push(json!({"name": name, "why": format!("files Blastfurnace didn't write are in the way: {}", clash.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "))}));
            continue;
        }
        if !dry_run {
            let r = (|| -> Result<()> {
                for e in &st.files {
                    let path = dest.join(&e.path);
                    no_links_below(dir, &path)?;
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    write_atomic(&path, &files[&e.path], e.executable)?;
                }
                if let Some(m) = &managed {
                    for old in m.files.keys().filter(|p| !files.contains_key(*p)) {
                        let _ = std::fs::remove_file(dest.join(old));
                        remove_empty_dirs(&dest, old);
                    }
                }
                Ok(())
            })();
            if let Err(e) = r {
                skipped.push(json!({"name": name, "why": format!("couldn't write: {e:#}")}));
                continue;
            }
            man.skills.insert(
                name.clone(),
                Managed {
                    skill: st.skill.clone(),
                    version: st.version.clone(),
                    number: st.number,
                    digest: st.digest.clone(),
                    files: st
                        .files
                        .iter()
                        .map(|e| (e.path.clone(), e.sha256.clone()))
                        .collect(),
                    synced_at: blastfurnace_proto::now_ms(),
                },
            );
        }
        let row = json!({"name": name, "number": st.number, "version": st.version, "files": st.files.len()});
        if fresh {
            written.push(row);
        } else {
            updated.push(row);
        }
    }
    if remove {
        let gone: Vec<String> = man
            .skills
            .keys()
            .filter(|n| !seen.contains(*n))
            .cloned()
            .collect();
        for name in gone {
            let m = man.skills[&name].clone();
            let dest = dir.join(&name);
            let changed = changed_here(&dest, &m);
            let missing = m.files.keys().filter(|p| !dest.join(p).exists()).count();
            if !changed.is_empty() && missing < m.files.len() {
                skipped.push(json!({"name": name, "why": format!("no longer granted, but changed on this machine, so it stays: {}", changed.join(", "))}));
                continue;
            }
            if !dry_run {
                if no_links_below(dir, &dest).is_ok() {
                    for p in m.files.keys() {
                        let _ = std::fs::remove_file(dest.join(p));
                        remove_empty_dirs(&dest, p);
                    }
                    let _ = std::fs::remove_dir(&dest);
                }
                man.skills.remove(&name);
            }
            removed.push(json!({"name": name}));
        }
    }
    if !dry_run {
        man.v = 1;
        man.company = company.to_string();
        man.server = server.to_string();
        man.save(dir)?;
    }
    Ok(json!({
        "dir": dir.display().to_string(), "dry_run": dry_run,
        "written": written, "updated": updated, "unchanged": unchanged, "removed": removed,
        "skipped": skipped, "refused": refused,
    }))
}

/// The skills folders for a target: `claude` (`<root>/.claude/skills`),
/// `codex` (`<root>/.agents/skills`) or `both`. The root is the home folder
/// unless `dir` names another (a project, say).
pub fn targets(target: &str, root: Option<&str>) -> Result<Vec<(&'static str, PathBuf)>> {
    let root = match root {
        Some(d) => PathBuf::from(d),
        None => std::env::var_os("HOME")
            .map(PathBuf::from)
            .context("no home folder; give dir")?,
    };
    let claude = ("claude", root.join(".claude").join("skills"));
    let codex = ("codex", root.join(".agents").join("skills"));
    Ok(match target {
        "claude" => vec![claude],
        "codex" => vec![codex],
        "both" | "" => vec![claude, codex],
        _ => bail!("invalid: target is claude, codex or both"),
    })
}

// MARK: Actions

fn os(r: &Value, k: &str) -> Option<String> {
    r[k].as_str().filter(|x| !x.is_empty()).map(str::to_string)
}

fn key(r: &Value) -> Result<String> {
    os(r, "skill")
        .or_else(|| os(r, "id"))
        .or_else(|| os(r, "name"))
        .context("invalid: which skill? give skill (a name or id)")
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn query(pairs: &[(&str, Option<String>)]) -> String {
    let q: Vec<String> = pairs
        .iter()
        .filter_map(|(k, v)| v.as_ref().map(|v| format!("{k}={}", enc(v))))
        .collect();
    if q.is_empty() {
        String::new()
    } else {
        format!("?{}", q.join("&"))
    }
}

/// An agent's run, from the request or the worker's environment.
fn run_of(r: &Value) -> Option<String> {
    os(r, "run").or_else(|| {
        std::env::var("BLASTFURNACE_RUN")
            .ok()
            .filter(|x| !x.is_empty())
    })
}

/// The skill actions (`skills`, `skill`, `skill_*`, `skills_*`).
pub(crate) fn action(c: &Client, action: &str, r: &Value) -> Result<Value> {
    let sess = c.require_session()?;
    match action {
        "skills" => c.get(
            &sess,
            &format!(
                "/v1/skills{}",
                query(&[
                    ("run", os(r, "run")),
                    ("space", os(r, "space")),
                    (
                        "served",
                        r["served"].as_bool().filter(|x| *x).map(|_| "true".into())
                    ),
                ])
            ),
            T,
        ),
        "skills_list" => {
            let list = c.get(
                &sess,
                &format!(
                    "/v1/skills{}",
                    query(&[
                        ("run", run_of(r)),
                        ("space", os(r, "space")),
                        ("served", Some("true".into()))
                    ])
                ),
                T,
            )?;
            Ok(json!(list
                .as_array()
                .into_iter()
                .flatten()
                .map(|x| json!({"name": x["name"], "description": x["description"], "version": x["version"], "number": x["number"]}))
                .collect::<Vec<_>>()))
        }
        "skill" => c.get(
            &sess,
            &format!(
                "/v1/skills/{}{}",
                enc(&key(r)?),
                query(&[
                    ("version", os(r, "version")),
                    ("run", os(r, "run")),
                    ("space", os(r, "space"))
                ])
            ),
            T,
        ),
        "skill_get" => {
            let v = c.get(
                &sess,
                &format!(
                    "/v1/skills/{}{}",
                    enc(&key(r)?),
                    query(&[
                        ("run", run_of(r)),
                        ("space", os(r, "space")),
                        ("via", Some("get".into()))
                    ])
                ),
                T,
            )?;
            let company = c.get(&sess, "/v1/company", T)?["id"]
                .as_str()
                .context("the server has no company id")?
                .to_string();
            let (st, files) =
                verified(&v, &company).map_err(|e| anyhow::anyhow!("forbidden: {e:#}"))?;
            Ok(
                json!({"name": st.name, "description": st.description, "version": st.version, "number": st.number,
                      "digest": st.digest, "files": files, "executable": v["executable"], "verified": true}),
            )
        }
        "skill_propose" => {
            let files: BTreeMap<String, String> = match (
                r.get("files").and_then(Value::as_object),
                os(r, "dir").or_else(|| os(r, "folder")),
            ) {
                (Some(f), _) => f
                    .iter()
                    .map(|(k, v)| {
                        Ok((
                            k.clone(),
                            v.as_str()
                                .context("invalid: files are {path: text}")?
                                .to_string(),
                        ))
                    })
                    .collect::<Result<_>>()?,
                (None, Some(d)) => read_folder(Path::new(&d))?,
                _ => bail!("invalid: give files {{path: text}} or dir (the skill's folder)"),
            };
            let merge_of: Vec<String> = match &r["merge_of"] {
                Value::Array(a) => a
                    .iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect(),
                Value::String(s) => s
                    .split(',')
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .map(str::to_string)
                    .collect(),
                _ => vec![],
            };
            c.post(&sess, "/v1/skills", &json!({"files": files, "space": os(r, "space"), "merge_of": merge_of, "note": os(r, "note")}))
        }
        "skill_review" => {
            let decision = match (os(r, "decision"), r.get("approve").and_then(Value::as_bool)) {
                (Some(d), _) => d,
                (None, Some(true)) => "approve".into(),
                (None, Some(false)) => "reject".into(),
                _ => bail!("invalid: decision is approve or reject"),
            };
            let version = os(r, "version").context("invalid: which version?")?;
            c.post(
                &sess,
                &format!("/v1/skills/{}/review", enc(&version)),
                &json!({"decision": decision, "note": os(r, "note"), "post": os(r, "post")}),
            )
        }
        "skill_grant" | "skill_revoke" => {
            let (scope, target) = if let Some(sp) = os(r, "space") {
                ("space", Some(sp))
            } else if let Some(a) = os(r, "account").or_else(|| os(r, "agent")) {
                ("account", Some(a))
            } else if r["company"] == true || os(r, "scope").as_deref() == Some("company") {
                ("company", None)
            } else {
                bail!("invalid: grant to company: true, a space or an account (an Apprentice's handle)")
            };
            c.post(
                &sess,
                &format!("/v1/skills/{}/grants", enc(&key(r)?)),
                &json!({"scope": scope, "target": target, "on": action == "skill_grant"}),
            )
        }
        "skill_versions" => c.get(&sess, &format!("/v1/skills/{}/versions", enc(&key(r)?)), T),
        "skill_rollback" => {
            let to = match &r["version"] {
                Value::Number(n) => n.to_string(),
                v => v
                    .as_str()
                    .context("invalid: which version? (an id or number)")?
                    .to_string(),
            };
            c.post(
                &sess,
                &format!("/v1/skills/{}/rollback", enc(&key(r)?)),
                &json!({"version": to}),
            )
        }
        "skill_usage" => c.get(
            &sess,
            &format!(
                "/v1/skills/_usage{}",
                query(&[("days", r["days"].as_i64().map(|d| d.to_string()))])
            ),
            T,
        ),
        "skill_curate" => c.post(
            &sess,
            "/v1/skills/_curate",
            &json!({"agent": os(r, "agent"), "days": r["days"].as_i64()}),
        ),
        "skills_sync" | "skill_pull" => {
            let dry_run = r["dry_run"].as_bool().unwrap_or(false);
            let company = c.get(&sess, "/v1/company", T)?["id"]
                .as_str()
                .context("the server has no company id")?
                .to_string();
            let mut skills = vec![];
            let remove = action == "skills_sync";
            if remove {
                let list = c.get(&sess, "/v1/skills?served=true", T)?;
                for x in list.as_array().into_iter().flatten() {
                    let id = x["id"].as_str().unwrap_or_default();
                    skills.push(c.get(&sess, &format!("/v1/skills/{}?via=sync", enc(id)), T)?);
                }
            } else {
                let v = c.get(&sess, &format!("/v1/skills/{}?via=pull", enc(&key(r)?)), T)?;
                ensure!(
                    v["served"] == true,
                    "forbidden: only an approved skill granted to you can be pulled"
                );
                skills.push(v);
            }
            let mut out = vec![];
            for (kind, dir) in targets(
                os(r, "target").as_deref().unwrap_or("both"),
                os(r, "dir").as_deref(),
            )? {
                let mut res = apply(&skills, &company, &sess.server, &dir, dry_run, remove)?;
                res["target"] = json!(kind);
                out.push(res);
            }
            Ok(json!({"company": company, "dry_run": dry_run, "targets": out}))
        }
        other => bail!("invalid: unknown action {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(root: &Path, files: &[(&str, &str)]) {
        for (p, t) in files {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        }
    }

    #[test]
    fn folders_are_read_strictly() {
        let d = tempfile::tempdir().unwrap();
        let s = d.path().join("sql-style");
        tree(
            &s,
            &[
                (
                    "SKILL.md",
                    "---\nname: sql-style\ndescription: Our SQL style.\n---\nUse lower case.\n",
                ),
                ("scripts/fmt.sh", "#!/bin/sh\necho hi\n"),
                (".DS_Store", "x"),
            ],
        );
        let f = read_folder(&s).unwrap();
        assert_eq!(f.keys().collect::<Vec<_>>(), ["SKILL.md", "scripts/fmt.sh"]);
        // The name must be the folder's.
        let other = d.path().join("other");
        tree(
            &other,
            &[("SKILL.md", "---\nname: sql-style\ndescription: d\n---\n")],
        );
        assert!(read_folder(&other).is_err());
        // No binary files, nothing too large.
        std::fs::write(s.join("logo.png"), [0x89u8, 0x50, 0xff, 0x00]).unwrap();
        assert!(read_folder(&s)
            .unwrap_err()
            .to_string()
            .contains("isn't text"));
        std::fs::remove_file(s.join("logo.png")).unwrap();
        std::fs::write(s.join("big.md"), "x".repeat(skill::MAX_FILE_BYTES + 1)).unwrap();
        assert!(read_folder(&s).unwrap_err().to_string().contains("larger"));
        std::fs::remove_file(s.join("big.md")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/hosts", s.join("hosts.md")).unwrap();
            assert!(read_folder(&s)
                .unwrap_err()
                .to_string()
                .contains("symbolic link"));
        }
    }

    #[test]
    fn targets_are_claude_and_codex_folders() {
        let t = targets("both", Some("/tmp/x")).unwrap();
        assert_eq!(t[0].1, PathBuf::from("/tmp/x/.claude/skills"));
        assert_eq!(t[1].1, PathBuf::from("/tmp/x/.agents/skills"));
        assert!(targets("vim", Some("/tmp/x")).is_err());
    }
}
