// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A Mac app's UI map (`uimap/1`), so an agent can act on the app by a
//! control's id instead of walking the accessibility tree.
//!
//! The app (Smithy by default) bundles `Contents/Resources/UIMap.json`:
//! its screens and their controls, each with a stable id, a label, a role
//! and what it does. While it runs it writes `ui-state.json` in its
//! Application Support folder: the screen it shows, the controls visible
//! and the one focused. `ui_do` and `ui_go` check the id against the map
//! and then ask the app itself, through its own `blastfurnace://ui/…` URL,
//! to press the control or show the screen.
//!
//! macOS only, and only on the person's own computer: these actions are in
//! [`crate::capability`]'s `ControlApp`, so a client inside a server refuses
//! them. Nothing runs through a shell: `mdfind`, `plutil` and `open` are
//! started with their arguments, after the app id is checked.
//!
//! The app's own thread owns the full format; this reads only the fields it
//! needs and ignores the rest.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Smithy, the app asked about when no `app` is given.
pub const DEFAULT_APP: &str = "jp.co.enfour.smithy";

/// Apps whose bundle name is known, to look for in /Applications when
/// Spotlight doesn't find them.
const KNOWN: &[(&str, &str)] = &[(DEFAULT_APP, "Smithy")];

/// The most read of a map, a state file or an Info.plist.
pub const MAX_BYTES: u64 = 4 << 20;

/// What the actions need from the machine, so tests can stand in for
/// Spotlight, the disk's app folders and `open`.
pub trait Host {
    /// Bundles Spotlight knows with this identifier.
    fn mdfind(&self, id: &str) -> Vec<PathBuf>;
    /// Folders with apps in them (`/Applications`, `~/Applications`).
    fn app_dirs(&self) -> Vec<PathBuf>;
    /// The person's home folder.
    fn home(&self) -> Option<PathBuf>;
    /// A string from an Info.plist. By default only XML plists are read.
    fn plist_string(&self, plist: &Path, key: &str) -> Option<String> {
        let bytes = read_capped(plist).ok()?;
        xml_plist_string(&String::from_utf8_lossy(&bytes), key)
    }
    /// Opens `url` with the app `bundle_id`, in the background.
    fn open(&self, bundle_id: &str, url: &str) -> Result<()>;
}

/// Answers `ui_map`, `ui_state`, `ui_do` and `ui_go` on this Mac.
#[cfg(target_os = "macos")]
pub fn action(action: &str, r: &Value) -> Result<Value> {
    run(action, r, &MacHost)
}

/// Elsewhere there is no app to map.
#[cfg(not(target_os = "macos"))]
pub fn action(action: &str, _r: &Value) -> Result<Value> {
    bail!("invalid: {action} works only on macOS: the UI map belongs to the Mac app")
}

/// The actions, with the machine given.
pub fn run(action: &str, r: &Value, host: &dyn Host) -> Result<Value> {
    let app = match r.get("app") {
        None | Some(Value::Null) => DEFAULT_APP.to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => bail!("invalid: app is a bundle identifier such as {DEFAULT_APP}"),
    };
    check_app_id(&app)?;
    match action {
        "ui_map" => {
            let (path, map) = load_map(&app, host)?;
            Ok(json!({"app": app, "path": path.display().to_string(), "map": map}))
        }
        "ui_state" => {
            let (path, state) = load_state(&app, host)?;
            Ok(json!({"app": app, "path": path.display().to_string(), "state": state}))
        }
        "ui_do" => {
            let id = arg(r, "id")?;
            let (_, map) = load_map(&app, host)?;
            let (screen, control, vars) = find_control(&map, &id).with_context(|| {
                format!("not found: {app}'s UI map has no element {id:?}; see ui_map")
            })?;
            let url = format!("blastfurnace://ui/do?id={}", encode(&id));
            host.open(&app, &url)?;
            let mut out = json!({"via": "url", "url": url, "app": app, "screen": screen, "id": id});
            if let Some(l) = control.get("label").and_then(Value::as_str) {
                out["label"] = json!(l);
            }
            if !vars.is_empty() {
                out["matched"] = json!({"id_pattern": control["id_pattern"], "values": vars});
            }
            // A control that runs a core action: the agent may call it
            // itself next time instead.
            let act = &control["action"];
            if act["kind"] == "mcp" {
                if let Some(name) = act["name"].as_str() {
                    if crate::ACTIONS.iter().any(|(a, _, _)| *a == name) {
                        out["action"] = json!(name);
                        let params = if act["params"].is_object() {
                            &act["params"]
                        } else {
                            &act["args"]
                        };
                        if params.is_object() {
                            out["args"] = fill(params, &vars);
                        }
                    }
                }
            }
            Ok(out)
        }
        "ui_go" => {
            let screen = arg(r, "screen")?;
            let (_, map) = load_map(&app, host)?;
            let known = screens(&map)
                .iter()
                .any(|s| s["id"].as_str() == Some(screen.as_str()));
            if !known {
                bail!("not found: {app}'s UI map has no screen {screen:?}; see ui_map");
            }
            let url = format!("blastfurnace://ui/go?screen={}", encode(&screen));
            host.open(&app, &url)?;
            Ok(json!({"via": "url", "url": url, "app": app, "screen": screen}))
        }
        other => bail!("unknown action {other:?}"),
    }
}

fn arg(r: &Value, k: &str) -> Result<String> {
    let v = r
        .get(k)
        .and_then(Value::as_str)
        .with_context(|| format!("invalid: {k} is required"))?;
    if v.is_empty() || v.len() > 256 || v.chars().any(char::is_control) {
        bail!("invalid: {k} isn't an id from the UI map");
    }
    Ok(v.to_string())
}

/// A bundle identifier: reverse-DNS, letters, digits and hyphens between
/// dots, at least two parts. Nothing a shell or a Spotlight query could
/// read as anything else.
pub fn check_app_id(id: &str) -> Result<()> {
    let parts: Vec<&str> = id.split('.').collect();
    let ok = id.len() <= 255
        && parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    if !ok {
        bail!("invalid: app must be a bundle identifier such as {DEFAULT_APP}");
    }
    Ok(())
}

/// Percent-encodes a query value (everything but unreserved characters).
pub fn encode(v: &str) -> String {
    v.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Reads a file of at most [`MAX_BYTES`].
fn read_capped(path: &Path) -> Result<Vec<u8>> {
    let f = std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let mut buf = Vec::new();
    f.take(MAX_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_BYTES {
        bail!("invalid: {} is larger than 4 MiB", path.display());
    }
    Ok(buf)
}

pub(crate) fn read_json(path: &Path) -> Result<Value> {
    let bytes = read_capped(path)?;
    serde_json::from_slice(&bytes)
        .with_context(|| format!("invalid: {} isn't JSON", path.display()))
}

/// A `<key>…</key><string>…</string>` pair from an XML property list.
pub fn xml_plist_string(text: &str, key: &str) -> Option<String> {
    let at = text.find(&format!("<key>{key}</key>"))?;
    let rest = &text[at..];
    let after_key = &rest[rest.find("</key>")? + 6..];
    let trimmed = after_key.trim_start();
    let body = trimmed.strip_prefix("<string>")?;
    let end = body.find("</string>")?;
    Some(
        body[..end]
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// The app's bundle on this Mac: what Spotlight finds, then the known name
/// in the app folders, then any app there whose Info.plist names the id.
/// Each candidate's CFBundleIdentifier must match.
pub fn find_bundle(app: &str, host: &dyn Host) -> Option<PathBuf> {
    let is_it = |b: &Path| {
        b.is_dir()
            && host
                .plist_string(&b.join("Contents/Info.plist"), "CFBundleIdentifier")
                .as_deref()
                == Some(app)
    };
    if let Some(b) = host.mdfind(app).into_iter().find(|b| is_it(b)) {
        return Some(b);
    }
    let dirs = host.app_dirs();
    if let Some((_, name)) = KNOWN.iter().find(|(id, _)| *id == app) {
        if let Some(b) = dirs
            .iter()
            .map(|d| d.join(format!("{name}.app")))
            .find(|b| is_it(b))
        {
            return Some(b);
        }
    }
    for d in &dirs {
        let Ok(entries) = std::fs::read_dir(d) else {
            continue;
        };
        let mut found: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "app"))
            .take(2000)
            .collect();
        found.sort();
        if let Some(b) = found.into_iter().find(|b| is_it(b)) {
            return Some(b);
        }
    }
    None
}

pub(crate) fn app_label(app: &str) -> &str {
    KNOWN
        .iter()
        .find(|(id, _)| *id == app)
        .map_or(app, |(_, n)| n)
}

/// The app's UI map, checked to be `uimap/1`.
pub fn load_map(app: &str, host: &dyn Host) -> Result<(PathBuf, Value)> {
    let bundle = find_bundle(app, host)
        .with_context(|| format!("not found: no app {} on this Mac", app_label(app)))?;
    let path = bundle.join("Contents/Resources/UIMap.json");
    if !path.is_file() {
        bail!(
            "not found: {} has no UIMap.json (a version without the UI map?)",
            app_label(app)
        );
    }
    let map = read_json(&path)?;
    if map["format"] != "uimap/1" {
        bail!(
            "invalid: {} isn't a uimap/1 map (format {})",
            path.display(),
            map["format"]
        );
    }
    if !map["screens"].is_array() {
        bail!("invalid: {} has no screens", path.display());
    }
    Ok((path, map))
}

fn screens(map: &Value) -> &[Value] {
    map["screens"].as_array().map_or(&[], Vec::as_slice)
}

/// The screen an element is on, the element, and the values a row
/// template's `id_pattern` (such as `smithy.card.{post}`) took from the id.
/// An exact `id` wins over a pattern. Screens list `elements`; `controls`
/// is read too, for maps written before uimap/1 settled.
fn find_control<'a>(map: &'a Value, id: &str) -> Option<(&'a str, &'a Value, Map<String, Value>)> {
    let elements = |s: &'a Value| {
        s["elements"]
            .as_array()
            .or_else(|| s["controls"].as_array())
            .map_or(&[][..], Vec::as_slice)
    };
    let exact = screens(map).iter().find_map(|s| {
        let c = elements(s).iter().find(|c| c["id"].as_str() == Some(id))?;
        Some((s["id"].as_str().unwrap_or(""), c, Map::new()))
    });
    exact.or_else(|| {
        screens(map).iter().find_map(|s| {
            elements(s).iter().find_map(|c| {
                let vars = match_pattern(c["id_pattern"].as_str()?, id)?;
                Some((s["id"].as_str().unwrap_or(""), c, vars))
            })
        })
    })
}

/// Matches `id` against a pattern whose `{name}` placeholders each stand
/// for one non-empty run of letters, digits, `_` or `-` (never a dot, so a
/// placeholder can't swallow the rest of an id). Answers the values.
pub fn match_pattern(pattern: &str, id: &str) -> Option<Map<String, Value>> {
    let mut vars = Map::new();
    let (mut p, mut rest) = (pattern, id);
    while !p.is_empty() {
        if let Some(open) = p.strip_prefix('{') {
            let close = open.find('}')?;
            let name = &open[..close];
            if name.is_empty() {
                return None;
            }
            let n = rest
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'))
                .unwrap_or(rest.len());
            if n == 0 {
                return None;
            }
            vars.insert(name.to_string(), json!(&rest[..n]));
            rest = &rest[n..];
            p = &open[close + 1..];
        } else {
            let lit = p.find('{').unwrap_or(p.len());
            rest = rest.strip_prefix(&p[..lit])?;
            p = &p[lit..];
        }
    }
    rest.is_empty().then_some(vars)
}

/// An action's params with each `{name}` the id filled in.
fn fill(v: &Value, vars: &Map<String, Value>) -> Value {
    match v {
        Value::String(t) => {
            if let Some(name) = t.strip_prefix('{').and_then(|t| t.strip_suffix('}')) {
                if let Some(val) = vars.get(name) {
                    return val.clone();
                }
            }
            let mut out = t.clone();
            for (k, val) in vars {
                if let Some(val) = val.as_str() {
                    out = out.replace(&format!("{{{k}}}"), val);
                }
            }
            json!(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| fill(x, vars)).collect()),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, x)| (k.clone(), fill(x, vars))).collect())
        }
        other => other.clone(),
    }
}

/// The folder name the app keeps its Application Support under.
fn support_name(app: &str, host: &dyn Host) -> Result<String> {
    if let Some((_, n)) = KNOWN.iter().find(|(id, _)| *id == app) {
        return Ok(n.to_string());
    }
    let bundle =
        find_bundle(app, host).with_context(|| format!("not found: no app {app} on this Mac"))?;
    let plist = bundle.join("Contents/Info.plist");
    let name = host
        .plist_string(&plist, "CFBundleName")
        .or_else(|| bundle.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let ok = !name.is_empty()
        && name.len() <= 100
        && name != "."
        && name != ".."
        && !name.contains(['/', '\0', ':']);
    if !ok {
        bail!("invalid: can't tell {app}'s Application Support folder");
    }
    Ok(name)
}

/// Where the running app writes `ui-state.json`: in its sandbox container,
/// else in Application Support.
pub fn state_paths(app: &str, host: &dyn Host) -> Result<Vec<PathBuf>> {
    let home = host.home().context("invalid: no home folder")?;
    let name = support_name(app, host)?;
    Ok(vec![
        home.join("Library/Containers")
            .join(app)
            .join("Data/Library/Application Support")
            .join(&name)
            .join("ui-state.json"),
        home.join("Library/Application Support")
            .join(&name)
            .join("ui-state.json"),
    ])
}

/// What the app shows now, checked to be uimap/1 state (`uistate/1`, an
/// early name, is read too).
pub fn load_state(app: &str, host: &dyn Host) -> Result<(PathBuf, Value)> {
    let path = state_paths(app, host)?
        .into_iter()
        .find(|p| p.is_file())
        .with_context(|| {
            format!(
                "not found: {} hasn't written ui-state.json; is it running?",
                app_label(app)
            )
        })?;
    let state = read_json(&path)?;
    if state["format"] != "uimap/1" && state["format"] != "uistate/1" {
        bail!(
            "invalid: {} isn't uimap/1 state (format {})",
            path.display(),
            state["format"]
        );
    }
    Ok((path, state))
}

/// This Mac: Spotlight, the app folders and `open`, each run as a program
/// with its arguments, never through a shell.
#[cfg(target_os = "macos")]
pub(crate) struct MacHost;

#[cfg(target_os = "macos")]
fn output(cmd: &str, args: &[&str]) -> Option<String> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < Duration::from_secs(5) => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut s = String::new();
    child
        .stdout
        .take()?
        .take(MAX_BYTES)
        .read_to_string(&mut s)
        .ok()?;
    Some(s)
}

#[cfg(target_os = "macos")]
impl Host for MacHost {
    fn mdfind(&self, id: &str) -> Vec<PathBuf> {
        // The id is checked (letters, digits, hyphens, dots), so it can't
        // end the quoted string.
        let query = format!("kMDItemCFBundleIdentifier == \"{id}\"");
        output("/usr/bin/mdfind", &[&query])
            .map(|s| s.lines().take(20).map(PathBuf::from).collect())
            .unwrap_or_default()
    }

    fn app_dirs(&self) -> Vec<PathBuf> {
        let mut d = vec![PathBuf::from("/Applications")];
        if let Some(h) = self.home() {
            d.push(h.join("Applications"));
        }
        d
    }

    fn home(&self) -> Option<PathBuf> {
        std::env::var_os("HOME").map(PathBuf::from)
    }

    fn plist_string(&self, plist: &Path, key: &str) -> Option<String> {
        let bytes = read_capped(plist).ok()?;
        if !bytes.starts_with(b"bplist") {
            return xml_plist_string(&String::from_utf8_lossy(&bytes), key);
        }
        // A binary plist: plutil reads it.
        let path = plist.to_str()?;
        output(
            "/usr/bin/plutil",
            &["-extract", key, "raw", "-o", "-", "--", path],
        )
        .map(|s| s.trim_end_matches('\n').to_string())
        .filter(|s| !s.is_empty())
    }

    fn open(&self, bundle_id: &str, url: &str) -> Result<()> {
        let status = std::process::Command::new("/usr/bin/open")
            .args(["-g", "-b", bundle_id, url])
            .stdin(std::process::Stdio::null())
            .status()
            .context("running open")?;
        if !status.success() {
            bail!("not found: couldn't open {bundle_id} ({status})");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        apps: PathBuf,
        home: PathBuf,
        spotlight: Vec<PathBuf>,
        opened: RefCell<Vec<(String, String)>>,
    }

    impl Host for Fake {
        fn mdfind(&self, _id: &str) -> Vec<PathBuf> {
            self.spotlight.clone()
        }
        fn app_dirs(&self) -> Vec<PathBuf> {
            vec![self.apps.clone()]
        }
        fn home(&self) -> Option<PathBuf> {
            Some(self.home.clone())
        }
        fn open(&self, bundle_id: &str, url: &str) -> Result<()> {
            self.opened
                .borrow_mut()
                .push((bundle_id.to_string(), url.to_string()));
            Ok(())
        }
    }

    fn plist(id: &str, name: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\n\
             <key>CFBundleIdentifier</key>\n\t<string>{id}</string>\n\
             <key>CFBundleName</key><string>{name}</string>\n</dict></plist>\n"
        )
    }

    fn bundle(dir: &Path, file: &str, id: &str, name: &str, map: Option<&Value>) -> PathBuf {
        let b = dir.join(file);
        std::fs::create_dir_all(b.join("Contents/Resources")).unwrap();
        std::fs::write(b.join("Contents/Info.plist"), plist(id, name)).unwrap();
        if let Some(m) = map {
            std::fs::write(b.join("Contents/Resources/UIMap.json"), m.to_string()).unwrap();
        }
        b
    }

    fn map() -> Value {
        json!({
            "format": "uimap/1",
            "app": DEFAULT_APP,
            "version": "1.4",
            "extra": {"ignored": true},
            "screens": [
                {"id": "feed", "title": "Feed", "elements": [
                    {"id": "feed.new_post", "label": "New Post", "role": "button",
                     "action": {"kind": "url", "url": "blastfurnace://compose"}},
                    {"id": "feed.mark_read", "label": "Mark All Read", "role": "button",
                     "action": {"kind": "mcp", "name": "mark_read", "params": {"post": "p_1"}}},
                    {"id": "smithy.card", "id_pattern": "smithy.card.{post}", "label": "Card",
                     "role": "row", "action": {"kind": "mcp", "name": "mark_read",
                     "params": {"post": "{post}", "note": "row {post}"}}},
                    {"id": "feed.bogus", "label": "Bogus", "role": "button",
                     "action": {"kind": "mcp", "name": "no_such_action"}}
                ]},
                {"id": "settings/general", "title": "General", "parent": "feed"},
                {"id": "old", "title": "Old", "controls": [{"id": "old.button", "label": "Old"}]}
            ]
        })
    }

    fn fake(t: &tempfile::TempDir) -> Fake {
        let apps = t.path().join("Applications");
        let home = t.path().join("home");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        Fake {
            apps,
            home,
            spotlight: vec![],
            opened: RefCell::new(vec![]),
        }
    }

    #[test]
    fn reads_the_map_from_the_known_bundle_and_checks_its_format() {
        let t = tempfile::tempdir().unwrap();
        let h = fake(&t);
        let e = run("ui_map", &json!({}), &h).unwrap_err().to_string();
        assert!(e.starts_with("not found: no app Smithy"), "{e}");
        bundle(&h.apps, "Smithy.app", DEFAULT_APP, "Smithy", Some(&map()));
        let out = run("ui_map", &json!({}), &h).unwrap();
        assert_eq!(out["app"], DEFAULT_APP);
        assert_eq!(out["map"]["screens"][0]["id"], "feed");
        assert!(out["path"]
            .as_str()
            .unwrap()
            .ends_with("Smithy.app/Contents/Resources/UIMap.json"));
        // Another format is refused.
        let mut other = map();
        other["format"] = json!("uimap/2");
        std::fs::write(
            h.apps.join("Smithy.app/Contents/Resources/UIMap.json"),
            other.to_string(),
        )
        .unwrap();
        let e = run("ui_map", &json!({}), &h).unwrap_err().to_string();
        assert!(e.starts_with("invalid:") && e.contains("uimap/1"), "{e}");
        // So is one too large to read.
        std::fs::write(
            h.apps.join("Smithy.app/Contents/Resources/UIMap.json"),
            vec![b' '; MAX_BYTES as usize + 1],
        )
        .unwrap();
        let e = run("ui_map", &json!({}), &h).unwrap_err().to_string();
        assert!(e.contains("larger than 4 MiB"), "{e}");
    }

    #[test]
    fn finds_other_apps_by_their_info_plist_and_spotlight() {
        let t = tempfile::tempdir().unwrap();
        let mut h = fake(&t);
        let butter = "jp.co.enfour.butter";
        // A renamed copy is still found by its identifier.
        bundle(&h.apps, "Other.app", "com.example.other", "Other", None);
        let b = bundle(&h.apps, "Butter Beta.app", butter, "Butter", Some(&map()));
        assert_eq!(find_bundle(butter, &h), Some(b.clone()));
        // Spotlight's answer is used first, but only when it matches.
        let elsewhere = bundle(&t.path().join("x"), "Butter.app", butter, "Butter", None);
        let wrong = bundle(
            &t.path().join("y"),
            "Butter.app",
            "com.example.not",
            "No",
            None,
        );
        h.spotlight = vec![wrong, elsewhere.clone()];
        assert_eq!(find_bundle(butter, &h), Some(elsewhere));
        assert_eq!(find_bundle("com.example.missing", &h), None);
    }

    #[test]
    fn bad_app_ids_are_refused() {
        let t = tempfile::tempdir().unwrap();
        let h = fake(&t);
        for bad in [
            json!("smithy"),
            json!("jp.co.enfour.smithy\" || true"),
            json!("jp.co.enfour.smithy; rm -rf ~"),
            json!("jp..smithy"),
            json!(".jp.smithy"),
            json!("jp.co/../smithy"),
            json!("jp.co.$(id)"),
            json!("jp.co.smithy\n"),
            json!(""),
            json!(7),
        ] {
            let e = run("ui_map", &json!({"app": bad}), &h)
                .unwrap_err()
                .to_string();
            assert!(e.starts_with("invalid: app"), "{bad}: {e}");
        }
        assert!(check_app_id("jp.co.enfour.smithy").is_ok());
        assert!(check_app_id("com.example.My-App2").is_ok());
        assert!(h.opened.borrow().is_empty());
    }

    #[test]
    fn do_checks_the_id_then_opens_the_apps_url() {
        let t = tempfile::tempdir().unwrap();
        let h = fake(&t);
        bundle(&h.apps, "Smithy.app", DEFAULT_APP, "Smithy", Some(&map()));
        // Unknown ids never reach the app.
        let e = run("ui_do", &json!({"id": "feed.nope"}), &h)
            .unwrap_err()
            .to_string();
        assert!(e.starts_with("not found:"), "{e}");
        let e = run("ui_go", &json!({"screen": "nowhere"}), &h)
            .unwrap_err()
            .to_string();
        assert!(e.starts_with("not found:"), "{e}");
        assert!(run("ui_do", &json!({}), &h).is_err());
        assert!(h.opened.borrow().is_empty());

        let out = run("ui_do", &json!({"id": "feed.new_post"}), &h).unwrap();
        assert_eq!(out["via"], "url");
        assert_eq!(out["url"], "blastfurnace://ui/do?id=feed.new_post");
        assert_eq!(out["screen"], "feed");
        assert_eq!(out["label"], "New Post");
        assert!(out.get("action").is_none());

        // A control that runs a core action names it.
        let out = run("ui_do", &json!({"id": "feed.mark_read"}), &h).unwrap();
        assert_eq!(out["action"], "mark_read");
        assert_eq!(out["args"], json!({"post": "p_1"}));
        // Only actions the core has.
        let out = run("ui_do", &json!({"id": "feed.bogus"}), &h).unwrap();
        assert!(out.get("action").is_none());

        // A row template matches a concrete id and fills its params.
        let out = run("ui_do", &json!({"id": "smithy.card.p_42"}), &h).unwrap();
        assert_eq!(out["url"], "blastfurnace://ui/do?id=smithy.card.p_42");
        assert_eq!(out["args"], json!({"post": "p_42", "note": "row p_42"}));
        assert_eq!(out["matched"]["values"], json!({"post": "p_42"}));
        for bad in ["smithy.card.", "smithy.card.p_1.x", "smithy.card.a b"] {
            assert!(run("ui_do", &json!({"id": bad}), &h).is_err(), "{bad}");
        }
        // Older maps that say controls still work.
        run("ui_do", &json!({"id": "old.button"}), &h).unwrap();
        let out = run("ui_go", &json!({"screen": "settings/general"}), &h).unwrap();
        assert_eq!(out["url"], "blastfurnace://ui/go?screen=settings%2Fgeneral");
        let opened = h.opened.borrow();
        assert_eq!(opened.len(), 6);
        assert!(opened.iter().all(|(b, _)| b == DEFAULT_APP));
        assert_eq!(
            opened[5].1,
            "blastfurnace://ui/go?screen=settings%2Fgeneral"
        );
    }

    #[test]
    fn ids_are_percent_encoded() {
        assert_eq!(encode("feed.new_post-1~"), "feed.new_post-1~");
        assert_eq!(encode("a b&c=d#e?"), "a%20b%26c%3Dd%23e%3F");
        assert_eq!(encode("投稿"), "%E6%8A%95%E7%A8%BF");
        assert_eq!(encode("x\"'`;$"), "x%22%27%60%3B%24");
    }

    #[test]
    fn state_comes_from_the_container_then_application_support() {
        let t = tempfile::tempdir().unwrap();
        let h = fake(&t);
        // Smithy's folder name is known without finding the bundle.
        let e = run("ui_state", &json!({}), &h).unwrap_err().to_string();
        assert!(e.contains("is it running?"), "{e}");
        let plain = h.home.join("Library/Application Support/Smithy");
        std::fs::create_dir_all(&plain).unwrap();
        let state = json!({"format": "uimap/1", "app": DEFAULT_APP, "screen": "feed",
            "window": "main", "focus": null, "selection": {"space": "s_1"},
            "visible": ["feed.new_post"], "enabled": {"feed.new_post": true},
            "values": {}, "updated_at": "2026-12-18T09:00:00Z", "more": 1});
        std::fs::write(plain.join("ui-state.json"), state.to_string()).unwrap();
        let out = run("ui_state", &json!({}), &h).unwrap();
        assert_eq!(out["state"]["screen"], "feed");
        assert!(out["path"]
            .as_str()
            .unwrap()
            .ends_with("Library/Application Support/Smithy/ui-state.json"));
        // The sandbox container wins when it has one.
        let boxed = h.home.join(format!(
            "Library/Containers/{DEFAULT_APP}/Data/Library/Application Support/Smithy"
        ));
        std::fs::create_dir_all(&boxed).unwrap();
        let mut s2 = state.clone();
        s2["screen"] = json!("settings/general");
        std::fs::write(boxed.join("ui-state.json"), s2.to_string()).unwrap();
        let out = run("ui_state", &json!({}), &h).unwrap();
        assert_eq!(out["state"]["screen"], "settings/general");
        assert!(out["path"]
            .as_str()
            .unwrap()
            .contains("Library/Containers/"));
        // Another format is refused.
        std::fs::write(boxed.join("ui-state.json"), r#"{"format":"x"}"#).unwrap();
        assert!(run("ui_state", &json!({}), &h)
            .unwrap_err()
            .to_string()
            .starts_with("invalid:"));

        // Another app's folder is its CFBundleName.
        let butter = "jp.co.enfour.butter";
        bundle(&h.apps, "Butter Beta.app", butter, "Butter", None);
        let p = state_paths(butter, &h).unwrap();
        assert!(p[0].ends_with(format!(
            "Library/Containers/{butter}/Data/Library/Application Support/Butter/ui-state.json"
        )));
        assert!(p[1].ends_with("Library/Application Support/Butter/ui-state.json"));
        // A name that would leave the folder is refused.
        bundle(&h.apps, "Evil.app", "com.example.evil", "../..", None);
        assert!(state_paths("com.example.evil", &h).is_err());
    }

    #[test]
    fn offered_by_the_local_mcp_server_and_refused_inside_one() {
        let names: Vec<String> = crate::mcp::tools()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        for a in ["ui_map", "ui_state", "ui_do", "ui_go"] {
            assert!(names.iter().any(|n| n == a), "{a} isn't offered");
        }
        let dir = tempfile::tempdir().unwrap();
        let c = crate::Client::open(&dir.path().join("c"), &[3u8; 32]).unwrap();
        // A bad id is refused before anything on the Mac is asked.
        let req = json!({"action": "ui_do", "id": "x", "app": "not an id"});
        let e = c.call(&req).unwrap_err().to_string();
        if cfg!(target_os = "macos") {
            assert!(e.starts_with("invalid: app"), "{e}");
        } else {
            assert!(e.contains("only on macOS"), "{e}");
        }
        c.set_server_side();
        let e = c.call(&req).unwrap_err().to_string();
        assert!(e.starts_with("forbidden:"), "{e}");
    }

    #[test]
    fn xml_plists() {
        let p = plist("a.b", "Tom &amp; Jerry");
        assert_eq!(
            xml_plist_string(&p, "CFBundleIdentifier").as_deref(),
            Some("a.b")
        );
        assert_eq!(
            xml_plist_string(&p, "CFBundleName").as_deref(),
            Some("Tom & Jerry")
        );
        assert_eq!(xml_plist_string(&p, "CFBundleVersion"), None);
    }
}
