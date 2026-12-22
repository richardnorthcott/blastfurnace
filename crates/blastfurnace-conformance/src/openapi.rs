// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The OpenAPI 3.1 description of the reference server's HTTP API
//! (`docs/reference/openapi.json`), made from the server's Rust source.
//!
//! Axum keeps its route table private, so, like the HTTP reference
//! (`docs/reference/http-api.md`), this reads every `.route("…", …)` in
//! `crates/blastfurnace-server/src` (tests left out) and then each
//! handler's signature and body:
//!
//! - **Path parameters** from the path; **query parameters** from a
//!   `Query<SomeStruct>` extractor's fields.
//! - **Request bodies**: a `Json<SomeStruct>` (or `Form<…>`) becomes a
//!   schema made from the struct's fields and their `#[serde(…)]`
//!   attributes (`rename`, `rename_all`, `default`, `skip`); `Json<Value>`,
//!   `Bytes` and `String` bodies are loose (`x-blastfurnace-shape: loose`).
//! - **Responses**: handlers build their answers with `json!({…})`, so a
//!   response lists the top-level keys of the `json!` objects the handler
//!   returns (`x-blastfurnace-shape: keys`), with a type only when the
//!   value is a literal. None of them is marked required: a key may be
//!   absent on some paths. Answers built elsewhere are loose.
//! - **Auth** (`x-blastfurnace-auth`), from what the handler and the
//!   functions it calls (two levels deep) do: `bearer` when they call
//!   `auth(&srv, &h)`; `admin` under `/v1/admin/` or through an admin
//!   helper; `token` for another bearer token (an app's, an
//!   integration's); `server-signature` for federation's signed
//!   server-to-server requests; `webhook-signature` for hooks checked by
//!   an HMAC or a provider's signature or secret header; `counter-token`
//!   for the Counter's customer links; `public` otherwise.
//! - **Summaries** from the handler's `///` comment; a link to the
//!   protocol section that describes the route, taken from the generated
//!   HTTP reference.
//!
//! The description says, in `info.description`, how many bodies are typed
//! and how many are loose. `blastfurnace-conformance --openapi` prints it;
//! `tests/openapi.rs` fails when the committed file is stale.

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

/// Where the server's source is, relative to the repository's root.
pub const SERVER_SRC: &str = "crates/blastfurnace-server/src";
/// The committed description, relative to the repository's root.
pub const OPENAPI_JSON: &str = "docs/reference/openapi.json";
const HTTP_API: &str = "docs/reference/http-api.md";

/// The routes the Smithy app and the conformance suite lean on: their
/// typing matters most, and the live check samples them first.
pub const CORE_PREFIXES: &[&str] = &[
    "/.well-known/blastfurnace",
    "/v1/register",
    "/v1/login",
    "/v1/logout",
    "/v1/me",
    "/v1/password",
    "/v1/devices",
    "/v1/directory",
    "/v1/events",
    "/v1/spaces",
    "/v1/feed",
    "/v1/tasks",
    "/v1/forge",
    "/v1/avatars",
    "/v1/time",
    "/v1/projects",
];

// ---- Reading Rust source, roughly ----

/// One source file: its module
/// path (`federation::routes`) and its code with the tests cut off.
struct File {
    module: String,
    code: String,
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// If `i` starts a comment, string or char literal, the index just past
/// it; otherwise `i`.
fn skip_lit(s: &str, i: usize) -> usize {
    let b = s.as_bytes();
    match b[i] {
        b'/' if b.get(i + 1) == Some(&b'/') => s[i..].find('\n').map_or(s.len(), |e| i + e),
        b'/' if b.get(i + 1) == Some(&b'*') => s[i + 2..].find("*/").map_or(s.len(), |e| i + e + 4),
        b'r' if (i == 0 || !is_ident(b[i - 1]))
            && matches!(b.get(i + 1), Some(b'#') | Some(b'"')) =>
        {
            let hashes = s[i + 1..].bytes().take_while(|c| *c == b'#').count();
            if b.get(i + 1 + hashes) != Some(&b'"') {
                return i;
            }
            let close = format!("\"{}", "#".repeat(hashes));
            let from = i + 2 + hashes;
            s[from..]
                .find(&close)
                .map_or(s.len(), |e| from + e + close.len())
        }
        b'"' => {
            let mut j = i + 1;
            while j < b.len() {
                match b[j] {
                    b'\\' => j += 2,
                    b'"' => return j + 1,
                    _ => j += 1,
                }
            }
            s.len()
        }
        b'\'' => {
            if b.get(i + 1) == Some(&b'\\') {
                return s[i + 3..].find('\'').map_or(s.len(), |e| i + 3 + e + 1);
            }
            let n = s[i + 1..].chars().next().map_or(1, char::len_utf8);
            if b.get(i + 1 + n) == Some(&b'\'') {
                i + 2 + n
            } else {
                i // a lifetime
            }
        }
        _ => i,
    }
}

/// The index of the bracket that closes the one at `open`.
fn matching(s: &str, open: usize) -> Option<usize> {
    let b = s.as_bytes();
    let (o, c) = match b[open] {
        b'(' => (b'(', b')'),
        b'{' => (b'{', b'}'),
        b'[' => (b'[', b']'),
        _ => return None,
    };
    let mut depth = 0usize;
    let mut i = open;
    while i < b.len() {
        let j = skip_lit(s, i);
        if j != i {
            i = j;
            continue;
        }
        if b[i] == o {
            depth += 1;
        } else if b[i] == c {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// `s` split at the commas outside any brackets (`<>` included).
fn split_top(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let (mut depth, mut start, mut i) = (0i32, 0usize, 0usize);
    while i < b.len() {
        let j = skip_lit(s, i);
        if j != i {
            i = j;
            continue;
        }
        match b[i] {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b'>' if i > 0 && b[i - 1] == b'-' => {}
            b')' | b']' | b'}' | b'>' => depth -= 1,
            b',' if depth == 0 => {
                out.push(s[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let last = s[start..].trim();
    if !last.is_empty() {
        out.push(last.to_string());
    }
    out
}

/// A type's name (path stripped) and its generic arguments:
/// `axum::Json<Vec<Foo>>` → (`Json`, [`Vec<Foo>`]).
fn ty_parts(t: &str) -> (String, Vec<String>) {
    let t = t.trim().trim_start_matches('&').trim();
    let t = if t.starts_with('\'') {
        t.split_once(' ').map_or(t, |x| x.1).trim()
    } else {
        t
    };
    let t = t.strip_prefix("mut ").unwrap_or(t).trim();
    match t.find('<') {
        Some(lt) if t.ends_with('>') => {
            let name = &t[..lt];
            let name = name.rsplit("::").next().unwrap_or(name).trim();
            (name.to_string(), split_top(&t[lt + 1..t.len() - 1]))
        }
        _ => (
            t.rsplit("::").next().unwrap_or(t).trim().to_string(),
            vec![],
        ),
    }
}

/// The `///` lines just above `at`, joined; attributes are passed over.
fn doc_above(code: &str, at: usize) -> String {
    let mut doc = Vec::new();
    for l in code[..at].lines().rev() {
        let l = l.trim();
        if l.starts_with("#[")
            || l.starts_with("#![")
            || l.ends_with(")]")
            || l.ends_with(',') && !l.starts_with("///")
        {
            continue;
        }
        match l.strip_prefix("///") {
            Some(d) => doc.push(d.trim().to_string()),
            None => break,
        }
    }
    doc.reverse();
    doc.join(" ").trim().to_string()
}

/// The `#[…]` attributes just above `at`, as one string.
fn attrs_above(code: &str, at: usize) -> String {
    let mut out = Vec::new();
    for l in code[..at].lines().rev() {
        let l = l.trim();
        if l.starts_with("#[") || l.starts_with("///") || l.starts_with("//") || l.ends_with(")]") {
            out.push(l.to_string());
        } else {
            break;
        }
    }
    out.join(" ")
}

/// The first sentence of a doc comment.
fn first_sentence(doc: &str) -> String {
    match doc.find(". ") {
        Some(i) => doc[..=i].to_string(),
        None => doc.to_string(),
    }
}

/// A function: its parameters, return type, body and doc comment.
struct Func<'a> {
    file: &'a File,
    params: String,
    ret: String,
    body: String,
    doc: String,
}

/// The value of `key = "…"` inside a `#[serde(…)]` attribute string.
fn serde_value(attrs: &str, key: &str) -> Option<String> {
    let mut from = 0;
    while let Some(i) = attrs[from..].find(key) {
        let at = from + i;
        from = at + key.len();
        if at > 0 && is_ident(attrs.as_bytes()[at - 1]) {
            continue;
        }
        let rest = attrs[at + key.len()..].trim_start();
        if let Some(rest) = rest.strip_prefix('=') {
            let rest = rest.trim_start().strip_prefix('"')?;
            return rest.split_once('"').map(|x| x.0.to_string());
        }
    }
    None
}

/// Whether a `#[serde(…)]` attribute string has the bare or valued `word`.
fn serde_has(attrs: &str, word: &str) -> bool {
    attrs.split("serde(").skip(1).any(|a| {
        let a = a.split(")]").next().unwrap_or(a);
        a.split(',').any(|p| {
            let p = p.trim();
            p == word || p.starts_with(&format!("{word} ")) || p.starts_with(&format!("{word}="))
        })
    })
}

fn rename(name: &str, rule: Option<&str>, variant: bool) -> String {
    let words: Vec<String> = if variant {
        // PascalCase → words
        let mut w = Vec::new();
        let mut cur = String::new();
        for c in name.chars() {
            if c.is_uppercase() && !cur.is_empty() {
                w.push(cur.clone());
                cur.clear();
            }
            cur.push(c);
        }
        if !cur.is_empty() {
            w.push(cur);
        }
        w.into_iter().map(|x| x.to_lowercase()).collect()
    } else {
        name.split('_').map(str::to_lowercase).collect()
    };
    let cap = |w: &str| {
        let mut c = w.chars();
        c.next()
            .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
            .unwrap_or_default()
    };
    match rule {
        Some("lowercase") => words.concat(),
        Some("UPPERCASE") => words.concat().to_uppercase(),
        Some("snake_case") => words.join("_"),
        Some("SCREAMING_SNAKE_CASE") => words.join("_").to_uppercase(),
        Some("kebab-case") => words.join("-"),
        Some("SCREAMING-KEBAB-CASE") => words.join("-").to_uppercase(),
        Some("camelCase") => words
            .iter()
            .enumerate()
            .map(|(i, w)| if i == 0 { w.clone() } else { cap(w) })
            .collect(),
        Some("PascalCase") => words.iter().map(|w| cap(w)).collect(),
        _ => name.to_string(),
    }
}

// ---- The source tree ----

struct Source {
    files: Vec<File>,
    /// Type name → (file index, offset of `struct`/`enum`).
    types: HashMap<String, Vec<(usize, usize)>>,
    /// Function name → (file index, offset of `fn`).
    fns: HashMap<String, Vec<(usize, usize)>>,
}

impl Source {
    fn load(root: &Path) -> Source {
        fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, String)>) {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, base, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let rel = p
                        .strip_prefix(base)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.push((rel, std::fs::read_to_string(&p).unwrap_or_default()));
                }
            }
        }
        let base = root.join(SERVER_SRC);
        let mut raw = Vec::new();
        walk(&base, &base, &mut raw);
        raw.sort();
        let mut files = Vec::new();
        for (rel, text) in raw {
            let code = text.split("#[cfg(test)]").next().unwrap_or("").to_string();
            let module = rel
                .trim_end_matches(".rs")
                .trim_end_matches("/mod")
                .replace('/', "::");
            files.push(File { module, code });
        }
        let mut types: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut fns: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        for (fi, f) in files.iter().enumerate() {
            let b = f.code.as_bytes();
            let mut i = 0;
            while i < b.len() {
                let j = skip_lit(&f.code, i);
                if j != i {
                    i = j;
                    continue;
                }
                if i == 0 || !is_ident(b[i - 1]) {
                    for kw in ["struct ", "enum "] {
                        if f.code[i..].starts_with(kw) {
                            let rest = &f.code[i + kw.len()..];
                            let n = rest.bytes().take_while(|c| is_ident(*c)).count();
                            if n > 0 {
                                types
                                    .entry(rest[..n].to_string())
                                    .or_default()
                                    .push((fi, i));
                            }
                        }
                    }
                    if f.code[i..].starts_with("fn ") {
                        let rest = &f.code[i + 3..];
                        let n = rest.bytes().take_while(|c| is_ident(*c)).count();
                        if n > 0 && matches!(rest.as_bytes().get(n), Some(b'(') | Some(b'<')) {
                            fns.entry(rest[..n].to_string()).or_default().push((fi, i));
                        }
                    }
                }
                i += 1;
            }
        }
        Source { files, types, fns }
    }

    fn file_of_module(&self, module: &str) -> Option<usize> {
        self.files.iter().position(|f| f.module == module)
    }

    /// Which definition of `name` a use in file `fi` means: one in that
    /// file, one its `use crate::…` lines import, or the only one.
    fn pick(
        &self,
        defs: Option<&Vec<(usize, usize)>>,
        fi: usize,
        name: &str,
        qualifier: &str,
    ) -> Option<(usize, usize)> {
        let defs = defs?;
        if !qualifier.is_empty() {
            let q = qualifier
                .trim_start_matches("crate::")
                .trim_start_matches("self::");
            let here = &self.files[fi].module;
            let candidates = [
                q.to_string(),
                if here == "lib" {
                    q.to_string()
                } else {
                    format!("{here}::{q}")
                },
            ];
            for c in candidates {
                if let Some(m) = self.file_of_module(&c) {
                    if let Some(d) = defs.iter().find(|d| d.0 == m) {
                        return Some(*d);
                    }
                }
            }
        }
        if let Some(d) = defs.iter().find(|d| d.0 == fi) {
            return Some(*d);
        }
        for l in self.files[fi].code.lines() {
            let l = l.trim();
            let Some(u) = l
                .strip_prefix("use crate::")
                .or_else(|| l.strip_prefix("pub(crate) use crate::"))
            else {
                continue;
            };
            let words: Vec<&str> = u
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .collect();
            if !words.contains(&name) {
                continue;
            }
            let module_path: Vec<&str> = u
                .split("::")
                .take_while(|w| !w.starts_with('{') && *w != name && !w.ends_with(';'))
                .collect();
            let m = if module_path.is_empty() {
                "lib".to_string()
            } else {
                module_path.join("::")
            };
            if let Some(m) = self.file_of_module(&m) {
                if let Some(d) = defs.iter().find(|d| d.0 == m) {
                    return Some(*d);
                }
            }
        }
        (defs.len() == 1).then(|| defs[0])
    }

    fn func(&self, fi: usize, qualified: &str) -> Option<Func<'_>> {
        let (q, name) = match qualified.rsplit_once("::") {
            Some((q, n)) => (q, n),
            None => ("", qualified),
        };
        let (fi, at) = self.pick(self.fns.get(name), fi, name, q)?;
        let file = &self.files[fi];
        let code = &file.code;
        let open = at + code[at..].find(['(', '<'])?;
        let open = if code.as_bytes()[open] == b'<' {
            open + code[open..].find('(')?
        } else {
            open
        };
        let close = matching(code, open)?;
        let params = code[open + 1..close].to_string();
        let brace = close + code[close..].find('{')?;
        let ret = code[close + 1..brace]
            .trim()
            .trim_start_matches("->")
            .trim()
            .to_string();
        let end = matching(code, brace)?;
        let line_start = code[..at].rfind('\n').map_or(0, |p| p + 1);
        Some(Func {
            file,
            params,
            ret,
            body: code[brace..=end].to_string(),
            doc: doc_above(code, line_start),
        })
    }
}

// ---- Schemas from Rust types ----

struct Schemas<'a> {
    src: &'a Source,
    components: BTreeMap<String, Value>,
    /// (file, offset) of each type already given a component, by name.
    named: HashMap<(usize, usize), String>,
}

impl<'a> Schemas<'a> {
    /// A schema for the Rust type `t` used in file `fi`, and whether it is
    /// fully typed (no loose part at the top).
    fn of(&mut self, t: &str, fi: usize) -> (Value, bool) {
        let t = t.trim();
        if t.starts_with('(') {
            return (json!({"type": "array"}), false);
        }
        if let Some(inner) = t.strip_prefix('[') {
            let inner = inner.trim_end_matches(']');
            let item = inner.split(';').next().unwrap_or(inner);
            let (s, typed) = self.of(item, fi);
            return (json!({"type": "array", "items": s}), typed);
        }
        let (name, args) = ty_parts(t);
        let arg = |i: usize| args.get(i).cloned().unwrap_or_default();
        match name.as_str() {
            "String" | "str" | "char" | "Cow" | "PathBuf" | "IpAddr" | "SocketAddr" => {
                (json!({"type": "string"}), true)
            }
            "u8" | "u16" | "u32" | "u64" | "usize" => {
                (json!({"type": "integer", "minimum": 0}), true)
            }
            "i8" | "i16" | "i32" | "i64" | "isize" => (json!({"type": "integer"}), true),
            "f32" | "f64" => (json!({"type": "number"}), true),
            "bool" => (json!({"type": "boolean"}), true),
            "Value" => (json!({}), false),
            "Map" => (json!({"type": "object"}), false),
            "Option" | "Box" | "Arc" | "Rc" => self.of(&arg(0), fi),
            "Vec" | "VecDeque" | "HashSet" | "BTreeSet" => {
                let (s, typed) = self.of(&arg(0), fi);
                (json!({"type": "array", "items": s}), typed)
            }
            "HashMap" | "BTreeMap" => {
                let (s, typed) = self.of(&arg(1), fi);
                (json!({"type": "object", "additionalProperties": s}), typed)
            }
            _ => {
                let q = t.split('<').next().unwrap_or(t);
                let q = q.rsplit_once("::").map_or("", |x| x.0);
                match self.src.pick(self.src.types.get(&name), fi, &name, q) {
                    Some(def) => self.component(&name, def),
                    None => (
                        json!({"description": format!("Rust type `{}`, not described here", t.replace(' ', ""))}),
                        false,
                    ),
                }
            }
        }
    }

    /// A `$ref` to the component for a struct or enum, made on first use.
    fn component(&mut self, name: &str, def: (usize, usize)) -> (Value, bool) {
        if let Some(n) = self.named.get(&def) {
            let typed = self.components[n]
                .get("x-blastfurnace-shape")
                .is_none_or(|s| s != "loose");
            return (json!({"$ref": format!("#/components/schemas/{n}")}), typed);
        }
        let file = &self.src.files[def.0];
        let cname = format!("{}.{name}", file.module.replace("::", "."));
        self.named.insert(def, cname.clone());
        // Placeholder, so a type that refers to itself ends.
        self.components.insert(cname.clone(), json!({}));
        let schema = self.describe(def);
        let typed = schema
            .get("x-blastfurnace-shape")
            .is_none_or(|s| s != "loose");
        self.components.insert(cname.clone(), schema);
        (
            json!({"$ref": format!("#/components/schemas/{cname}")}),
            typed,
        )
    }

    fn describe(&mut self, (fi, at): (usize, usize)) -> Value {
        let code = &self.src.files[fi].code;
        let line_start = code[..at].rfind('\n').map_or(0, |p| p + 1);
        let attrs = attrs_above(code, line_start);
        let doc = doc_above(code, line_start);
        let is_enum = code[at..].starts_with("enum ");
        let head_end = at + code[at..].find(['{', '(', ';']).unwrap_or(0);
        let mut schema = Map::new();
        if !doc.is_empty() {
            schema.insert("description".into(), json!(doc));
        }
        let loose = |mut m: Map<String, Value>, why: &str| {
            m.insert("x-blastfurnace-shape".into(), json!("loose"));
            let d = m
                .get("description")
                .and_then(Value::as_str)
                .map(|d| format!("{d} ({why})"))
                .unwrap_or_else(|| why.to_string());
            m.insert("description".into(), json!(d));
            Value::Object(m)
        };
        if code.as_bytes().get(head_end) != Some(&b'{') {
            if serde_has(&attrs, "transparent") || code.as_bytes().get(head_end) == Some(&b'(') {
                let close = matching(code, head_end).unwrap_or(head_end);
                let inner = split_top(&code[head_end + 1..close]);
                if inner.len() == 1 {
                    let t = inner[0]
                        .trim_start_matches("pub(crate) ")
                        .trim_start_matches("pub ");
                    let (s, _) = self.of(t, fi);
                    return s;
                }
            }
            return loose(schema, "a tuple or unit type");
        }
        let close = matching(code, head_end).unwrap_or(code.len() - 1);
        let body = code[head_end + 1..close].to_string();
        let rule = serde_value(&attrs, "rename_all");
        if is_enum {
            let mut names = Vec::new();
            let mut unit = true;
            for v in split_top(&strip_comments(&body)) {
                let v = strip_attrs(&v);
                let v_attrs = v.0;
                let v = v.1.trim();
                if v.is_empty() {
                    continue;
                }
                if v.contains('(') || v.contains('{') {
                    unit = false;
                }
                let n: String = v
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                names.push(
                    serde_value(&v_attrs, "rename")
                        .unwrap_or_else(|| rename(&n, rule.as_deref(), true)),
                );
            }
            if unit && !serde_has(&attrs, "untagged") {
                schema.insert("type".into(), json!("string"));
                schema.insert("enum".into(), json!(names));
                return Value::Object(schema);
            }
            let tag = serde_value(&attrs, "tag");
            let why = match tag {
                Some(t) => format!("an enum tagged by `{t}`: one of {}", names.join(", ")),
                None => format!("an enum: one of {}", names.join(", ")),
            };
            schema.insert("type".into(), json!("object"));
            return loose(schema, &why);
        }
        let all_default = serde_has(&attrs, "default");
        let mut props = Map::new();
        let mut required = Vec::new();
        let mut loose_part = false;
        for field in split_top(&body) {
            let (f_attrs, rest) = strip_attrs(&field);
            let f_doc: String = field
                .lines()
                .filter_map(|l| l.trim().strip_prefix("///"))
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(" ");
            let rest = strip_comments(&rest);
            let rest = rest.trim();
            let rest = rest
                .strip_prefix("pub(crate) ")
                .or_else(|| rest.strip_prefix("pub(super) "))
                .or_else(|| rest.strip_prefix("pub "))
                .unwrap_or(rest);
            let Some((name, ty)) = rest.split_once(':') else {
                continue;
            };
            let name = name.trim().trim_start_matches("r#");
            let ty = ty.trim();
            if serde_has(&f_attrs, "skip") || serde_has(&f_attrs, "skip_deserializing") {
                continue;
            }
            if serde_has(&f_attrs, "flatten") {
                loose_part = true;
                schema.insert("additionalProperties".into(), json!(true));
                continue;
            }
            let key = serde_value(&f_attrs, "rename")
                .unwrap_or_else(|| rename(name, rule.as_deref(), false));
            let (mut s, typed) = self.of(ty, fi);
            if !typed && s.get("$ref").is_none() {
                loose_part = loose_part || s.as_object().is_some_and(|m| m.is_empty());
            }
            if !f_doc.is_empty() {
                if let Some(m) = s.as_object_mut() {
                    if m.contains_key("$ref") {
                        s = json!({"allOf": [s], "description": f_doc});
                    } else {
                        m.insert("description".into(), json!(f_doc));
                    }
                }
            }
            let optional = ty_parts(ty).0 == "Option"
                || all_default
                || serde_has(&f_attrs, "default")
                || serde_has(&f_attrs, "skip_serializing_if");
            if !optional {
                required.push(key.clone());
            }
            props.insert(key, s);
        }
        schema.insert("type".into(), json!("object"));
        schema.insert("properties".into(), Value::Object(props));
        if !required.is_empty() {
            required.sort();
            schema.insert("required".into(), json!(required));
        }
        if loose_part {
            schema.insert("x-blastfurnace-shape".into(), json!("partly-loose"));
        }
        Value::Object(schema)
    }
}

/// Drops `//` comments (not `///`, which `strip_attrs` keeps for docs).
fn strip_comments(s: &str) -> String {
    s.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A field or variant's `#[…]` attributes, and the rest.
fn strip_attrs(s: &str) -> (String, String) {
    let mut attrs = String::new();
    let mut rest = strip_comments(s);
    loop {
        let t = rest.trim_start();
        if !t.starts_with("#[") {
            return (attrs, t.to_string());
        }
        let off = rest.len() - t.len();
        let Some(close) = matching(&rest, off + 1) else {
            return (attrs, t.to_string());
        };
        attrs.push_str(&rest[off..=close]);
        attrs.push(' ');
        rest = rest[close + 1..].to_string();
    }
}

// ---- Responses: the keys of the json! objects a handler returns ----

/// Top-level keys of the object literal starting at `open` (a `{`), with
/// a type when the value is a literal.
fn object_keys(s: &str, open: usize) -> Vec<(String, Value)> {
    let Some(close) = matching(s, open) else {
        return vec![];
    };
    let mut out = Vec::new();
    for part in split_top(&s[open + 1..close]) {
        let part = part.trim();
        let Some(rest) = part.strip_prefix('"') else {
            continue;
        };
        let Some(end) = rest.find('"') else { continue };
        let key = &rest[..end];
        let Some(v) = rest[end + 1..].trim_start().strip_prefix(':') else {
            continue;
        };
        let v = v.trim();
        let ty = if v.starts_with('"') || v.starts_with("format!") {
            json!({"type": "string"})
        } else if v == "true" || v == "false" {
            json!({"type": "boolean"})
        } else if v.starts_with('[') {
            json!({"type": "array"})
        } else if v.starts_with('{') {
            json!({"type": "object"})
        } else if v.parse::<i64>().is_ok() {
            json!({"type": "integer"})
        } else if v == "null" {
            json!({"type": "null"})
        } else {
            json!({})
        };
        if !key.is_empty() && !key.contains(' ') {
            out.push((key.to_string(), ty));
        }
    }
    out
}

/// The keys of the answers a handler builds: `Json(json!({…}))` first,
/// else `Ok(json!({…}))` (often inside a `blocking` closure).
fn response_keys(body: &str) -> BTreeMap<String, Value> {
    let mut direct = BTreeMap::new();
    let mut inner = BTreeMap::new();
    for (i, _) in body.match_indices("json!(") {
        let before = body[..i].trim_end();
        let open = i + "json!(".len();
        let Some(brace) = body[open..]
            .find(|c: char| !c.is_whitespace())
            .map(|o| open + o)
        else {
            continue;
        };
        if body.as_bytes()[brace] != b'{' {
            continue;
        }
        // `let mut v = json!({…})` … `Ok(v)`: v's keys, and those set
        // later with `v["key"] = …`.
        let named = before.strip_suffix('=').and_then(|b| {
            let name = b.trim_end().rsplit(|c: char| c.is_whitespace()).next()?;
            let decl = b.trim_end()[..b.trim_end().len() - name.len()].trim_end();
            (decl.ends_with("let") || decl.ends_with("let mut"))
                .then_some(name)
                .filter(|n| body.contains(&format!("Ok({n})")))
        });
        let target = if before.ends_with("Json(") {
            &mut direct
        } else if before.ends_with("Ok(") || named.is_some() {
            &mut inner
        } else {
            continue;
        };
        if let Some(n) = named {
            let set = format!("{n}[\"");
            for (j, _) in body.match_indices(&set) {
                let rest = &body[j + set.len()..];
                if let Some(end) = rest.find("\"]") {
                    let k = &rest[..end];
                    if rest[end + 2..].trim_start().starts_with('=') && !k.contains(' ') {
                        target.entry(k.to_string()).or_insert(json!({}));
                    }
                }
            }
        }
        for (k, t) in object_keys(body, brace) {
            match target.get(&k) {
                Some(old) if *old != t => {
                    target.insert(k, json!({}));
                }
                Some(_) => {}
                None => {
                    target.insert(k, t);
                }
            }
        }
    }
    // An error answer isn't the route's answer.
    direct.remove("error");
    if direct.is_empty() {
        inner.remove("error");
        inner
    } else {
        direct
    }
}

// ---- Auth ----

/// Names a body calls as functions (`name(` or `path::name(`, not
/// `.method(`), with their paths.
fn calls(body: &str) -> BTreeSet<String> {
    let b = body.as_bytes();
    let mut out = BTreeSet::new();
    let mut i = 0;
    while i < b.len() {
        let j = skip_lit(body, i);
        if j != i {
            i = j;
            continue;
        }
        if b[i] == b'(' && i > 0 && is_ident(b[i - 1]) {
            let start = body[..i]
                .rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
                .map_or(0, |p| p + 1);
            let name = body[start..i].trim_start_matches(':');
            let method = start > 0 && b[start - 1] == b'.';
            let first = name.as_bytes().first().copied().unwrap_or(b'A');
            if !method && !name.is_empty() && first.is_ascii_lowercase() && !name.ends_with('!') {
                out.insert(name.to_string());
            }
        }
        i += 1;
    }
    out
}

/// Auth markers in a function body, before following what it calls.
fn auth_marks(body: &str, called: &BTreeSet<String>) -> BTreeSet<&'static str> {
    let mut out = BTreeSet::new();
    let last = |q: &String| q.rsplit("::").next().unwrap_or(q).to_string();
    let names: BTreeSet<String> = called.iter().map(last).collect();
    if names.contains("auth") {
        out.insert("bearer");
    }
    if names.contains("app_auth")
        || names.contains("bearer")
        || body.contains("get(\"authorization\")")
    {
        out.insert("token");
    }
    if ["verify", "verify_max", "signed"]
        .iter()
        .any(|v| body.contains(&format!("{v}(srv")) || body.contains(&format!("{v}(&srv")))
    {
        out.insert("server-signature");
    }
    for (at, _) in body.match_indices("\"x-") {
        let h = body[at + 1..].split('"').next().unwrap_or("");
        if h.starts_with("x-counter-") {
            out.insert("counter-token");
        } else if h.contains("signature") || h.contains("secret") || h.ends_with("-token") {
            out.insert("webhook-signature");
        }
    }
    out
}

/// Auth markers of the function `name` used in file `fi`, following the
/// functions it calls two levels deep (`admin(&srv, &h)` that calls
/// `auth`, `writer(&srv, &h)` that reads an integration token).
fn auth_of(src: &Source, fi: usize, name: &str, depth: u8) -> BTreeSet<&'static str> {
    let Some(f) = src.func(fi, name) else {
        return BTreeSet::new();
    };
    let called = calls(&f.body);
    let mut out = auth_marks(&f.body, &called);
    if depth == 0 {
        return out;
    }
    let here = src
        .files
        .iter()
        .position(|x| std::ptr::eq(x, f.file))
        .unwrap_or(fi);
    let own = name.rsplit("::").next().unwrap_or(name);
    for callee in &called {
        let short = callee.rsplit("::").next().unwrap_or(callee);
        if short == own || !src.fns.contains_key(short) {
            continue;
        }
        let sub = auth_of(src, here, callee, depth - 1);
        if (sub.contains("bearer") || sub.contains("admin")) && short.contains("admin") {
            out.insert("admin");
        }
        out.extend(sub);
    }
    out
}

/// The answer keys of the one function a handler hands its answer to,
/// when the handler builds none itself.
fn helper_keys(src: &Source, fi: usize, body: &str) -> BTreeMap<String, Value> {
    let mut found = Vec::new();
    for callee in calls(body) {
        let short = callee.rsplit("::").next().unwrap_or(&callee);
        if !src.fns.contains_key(short) {
            continue;
        }
        let Some(f) = src.func(fi, &callee) else {
            continue;
        };
        if !(f.ret.ends_with("Value>") || f.ret == "Value" || f.ret.contains("Json<Value>")) {
            continue;
        }
        let k = response_keys(&f.body);
        if !k.is_empty() {
            found.push(k);
        }
    }
    if found.len() == 1 {
        found.pop().unwrap()
    } else {
        BTreeMap::new()
    }
}

// ---- The description ----

struct Route {
    path: String,
    methods: Vec<(String, String)>,
    file: usize,
}

const METHODS: &[&str] = &[
    "get", "post", "put", "patch", "delete", "head", "options", "any",
];

fn routes(src: &Source) -> Vec<Route> {
    let mut out = Vec::new();
    for (fi, f) in src.files.iter().enumerate() {
        let code = &f.code;
        for (at, m) in code.match_indices(".route(") {
            let Some(close) = matching(code, at + m.len() - 1) else {
                continue;
            };
            let args = &code[at + m.len()..close];
            let Some(rest) = args.trim_start().strip_prefix('"') else {
                continue;
            };
            let end = rest.find('"').unwrap_or(0);
            let path = rest[..end].to_string();
            let expr = &rest[end + 1..];
            let mut methods = Vec::new();
            for (i, _) in expr.match_indices('(') {
                let before = &expr[..i];
                let w = before
                    .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .map_or(0, |p| p + 1);
                let word = &before[w..];
                if !METHODS.contains(&word) {
                    continue;
                }
                let inner_end = matching(expr, i).unwrap_or(expr.len());
                let inner = expr[i + 1..inner_end].trim();
                let handler = if inner
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == ':')
                {
                    inner.to_string()
                } else {
                    String::new()
                };
                methods.push((word.to_string(), handler));
            }
            out.push(Route {
                path,
                methods,
                file: fi,
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// The OpenAPI form of an Axum path (`{*rest}` → `{rest}`), and its
/// parameter names.
fn openapi_path(path: &str) -> (String, Vec<String>) {
    let mut names = Vec::new();
    let p = path
        .split('/')
        .map(|seg| {
            if let Some(n) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                let n = n.trim_start_matches('*');
                names.push(n.to_string());
                format!("{{{n}}}")
            } else {
                seg.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    (p, names)
}

/// Per path shape, the first "Described in" link of the HTTP reference.
fn described_in(root: &Path) -> HashMap<String, (String, String)> {
    let text = std::fs::read_to_string(root.join(HTTP_API)).unwrap_or_default();
    let mut out = HashMap::new();
    for l in text.lines() {
        let Some(rest) = l.strip_prefix("| `") else {
            continue;
        };
        let Some((path, rest)) = rest.split_once('`') else {
            continue;
        };
        let cells: Vec<&str> = rest.split(" | ").collect();
        let Some(desc) = cells.get(2) else { continue };
        if let Some(open) = desc.find("](") {
            if desc.starts_with('[') {
                let label = desc[1..open].replace("\\|", "|");
                let url = desc[open + 2..].split(')').next().unwrap_or("").to_string();
                out.insert(path.to_string(), (label, url));
            }
        }
    }
    out
}

/// Counts for the description and the report.
#[derive(Default, Debug, Clone)]
pub struct Coverage {
    pub paths: usize,
    pub operations: usize,
    pub unresolved_handlers: usize,
    pub bodies: usize,
    pub bodies_typed: usize,
    pub queries: usize,
    pub queries_typed: usize,
    pub responses_keyed: usize,
    pub json_responses: usize,
    pub by_auth: BTreeMap<String, usize>,
}

/// The OpenAPI description of the server whose repository is at `root`.
pub fn generate(root: &Path, version: &str) -> (Value, Coverage) {
    let src = Source::load(root);
    let docs = described_in(root);
    let mut schemas = Schemas {
        src: &src,
        components: BTreeMap::new(),
        named: HashMap::new(),
    };
    let mut paths: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut cov = Coverage::default();
    let mut tags = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for r in routes(&src) {
        let (path, names) = openapi_path(&r.path);
        let file = &src.files[r.file];
        let tag = match file.module.as_str() {
            "lib" => "core".to_string(),
            m => m.split("::").next().unwrap_or(m).to_string(),
        };
        tags.insert(tag.clone());
        let methods: Vec<(String, String)> = r
            .methods
            .iter()
            .flat_map(|(m, h)| {
                if m == "any" {
                    ["get", "post", "put", "patch", "delete"]
                        .iter()
                        .map(|x| (x.to_string(), h.clone()))
                        .collect()
                } else {
                    vec![(m.clone(), h.clone())]
                }
            })
            .collect();
        for (method, handler) in methods {
            let entry = paths.entry(path.clone()).or_default();
            if entry.contains_key(&method) {
                continue;
            }
            cov.operations += 1;
            let mut op = Map::new();
            op.insert("tags".into(), json!([tag]));
            let short = handler.rsplit("::").next().unwrap_or(&handler);
            // Unique, as OpenAPI requires: `/web` and `/web/` would share one.
            let mut id = format!(
                "{method}_{}",
                path.trim_matches('/')
                    .replace(['/', '.', '-'], "_")
                    .replace(['{', '}'], "")
            );
            while !ids.insert(id.clone()) {
                id.push('_');
            }
            op.insert("operationId".into(), json!(id));
            let func = if handler.is_empty() {
                None
            } else {
                src.func(r.file, &handler)
            };
            if func.is_none() {
                cov.unresolved_handlers += 1;
            }
            let handler_file = func
                .as_ref()
                .and_then(|f| src.files.iter().position(|x| std::ptr::eq(x, f.file)))
                .unwrap_or(r.file);
            if let Some(f) = &func {
                if !f.doc.is_empty() {
                    op.insert("summary".into(), json!(first_sentence(&f.doc)));
                    if f.doc.len() > first_sentence(&f.doc).len() {
                        op.insert("description".into(), json!(f.doc));
                    }
                }
            }
            if let Some((label, url)) = docs.get(&r.path) {
                op.insert(
                    "externalDocs".into(),
                    json!({"description": label, "url": url}),
                );
            }
            op.insert(
                "x-blastfurnace-handler".into(),
                json!(format!("{}::{short}", src.files[handler_file].module)),
            );
            // Auth.
            let marks = if func.is_some() {
                auth_of(&src, handler_file, short, 2)
            } else {
                BTreeSet::new()
            };
            let auth =
                if path.starts_with("/v1/admin/") || path == "/v1/admin" || marks.contains("admin")
                {
                    "admin"
                } else if marks.contains("bearer") {
                    "bearer"
                } else if marks.contains("token") {
                    "token"
                } else if marks.contains("server-signature") {
                    "server-signature"
                } else if marks.contains("webhook-signature") {
                    "webhook-signature"
                } else if marks.contains("counter-token") {
                    "counter-token"
                } else {
                    "public"
                };
            *cov.by_auth.entry(auth.to_string()).or_default() += 1;
            op.insert("x-blastfurnace-auth".into(), json!(auth));
            op.insert(
                "security".into(),
                if matches!(auth, "admin" | "bearer" | "token") {
                    json!([{"bearer": []}])
                } else {
                    json!([])
                },
            );
            // Parameters, body.
            let mut params: Vec<Value> = names
                .iter()
                .map(|n| json!({"name": n, "in": "path", "required": true, "schema": {"type": "string"}}))
                .collect();
            let mut body: Option<Value> = None;
            let mut free_query = false;
            if let Some(f) = &func {
                for p in split_top(&f.params) {
                    let Some((_, ty)) = p.split_once(':') else {
                        continue;
                    };
                    let ty = ty.trim();
                    let (outer, args) = ty_parts(ty);
                    let (outer, args, optional) = if outer == "Option" {
                        let (o, a) = ty_parts(args.first().map_or("", String::as_str));
                        (o, a, true)
                    } else {
                        (outer, args, false)
                    };
                    let arg = args.first().cloned().unwrap_or_default();
                    match outer.as_str() {
                        "Json" | "Form" => {
                            cov.bodies += 1;
                            let (s, typed) = schemas.of(&arg, handler_file);
                            let typed = typed && s.get("$ref").is_some();
                            if typed {
                                cov.bodies_typed += 1;
                            }
                            let mut content = Map::new();
                            let ct = if outer == "Json" {
                                "application/json"
                            } else {
                                "application/x-www-form-urlencoded"
                            };
                            let mut s = s;
                            if !typed {
                                if let Some(m) = s.as_object_mut() {
                                    m.insert("x-blastfurnace-shape".into(), json!("loose"));
                                }
                            }
                            content.insert(ct.into(), json!({"schema": s}));
                            body = Some(json!({"required": !optional, "content": content}));
                        }
                        "Query" => {
                            cov.queries += 1;
                            let (name, _) = ty_parts(&arg);
                            if matches!(name.as_str(), "HashMap" | "BTreeMap" | "Value") {
                                free_query = true;
                                continue;
                            }
                            let (s, _) = schemas.of(&arg, handler_file);
                            let resolved = s
                                .get("$ref")
                                .and_then(Value::as_str)
                                .and_then(|r| r.rsplit('/').next())
                                .and_then(|n| schemas.components.get(n))
                                .cloned();
                            let Some(obj) = resolved.filter(|o| o.get("properties").is_some())
                            else {
                                free_query = true;
                                continue;
                            };
                            cov.queries_typed += 1;
                            let req: BTreeSet<&str> = obj["required"]
                                .as_array()
                                .map(|a| a.iter().filter_map(Value::as_str).collect())
                                .unwrap_or_default();
                            for (k, v) in obj["properties"].as_object().unwrap() {
                                let mut q = json!({"name": k, "in": "query", "required": req.contains(k.as_str()), "schema": v});
                                if let Some(d) = v.get("description") {
                                    q["description"] = d.clone();
                                }
                                params.push(q);
                            }
                        }
                        "Bytes" | "Body" | "String" if body.is_none() => {
                            let ct = if outer == "String" {
                                "text/plain"
                            } else {
                                "application/octet-stream"
                            };
                            cov.bodies += 1;
                            body = Some(
                                json!({"required": true, "content": {ct: {"schema": {"x-blastfurnace-shape": "loose"}}}}),
                            );
                        }
                        "Multipart" => {
                            cov.bodies += 1;
                            body = Some(
                                json!({"required": true, "content": {"multipart/form-data": {"schema": {"type": "object", "x-blastfurnace-shape": "loose"}}}}),
                            );
                        }
                        "Path" => {
                            // Path parameters come from the route's path; a
                            // number type is noted on the parameter.
                            let (n, a) = ty_parts(&arg);
                            let tys: Vec<String> = if n.is_empty() && arg.starts_with('(') {
                                split_top(arg.trim_start_matches('(').trim_end_matches(')'))
                            } else {
                                let _ = a;
                                vec![arg.clone()]
                            };
                            for (p, t) in params.iter_mut().zip(tys) {
                                let (s, _) = schemas.of(&t, handler_file);
                                if s.get("type").is_some() {
                                    p["schema"] = s;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            if free_query {
                op.insert("x-blastfurnace-query".into(), json!("free-form"));
            }
            if !params.is_empty() {
                op.insert("parameters".into(), json!(params));
            }
            if let Some(b) = body {
                op.insert("requestBody".into(), b);
            }
            // Responses.
            let ret = func.as_ref().map(|f| f.ret.clone()).unwrap_or_default();
            let ret_name = ty_parts(&ret).0;
            let mut ok = Map::new();
            ok.insert("description".into(), json!("Success"));
            let json_answer =
                ret.contains("ApiResult") || ret.contains("Json<") || ret_name == "ApiResult";
            if json_answer {
                cov.json_responses += 1;
                let mut keys = func
                    .as_ref()
                    .map(|f| response_keys(&f.body))
                    .unwrap_or_default();
                if keys.is_empty() {
                    if let Some(f) = &func {
                        keys = helper_keys(&src, handler_file, &f.body);
                    }
                }
                let schema = if keys.is_empty() {
                    json!({"type": "object", "x-blastfurnace-shape": "loose"})
                } else {
                    cov.responses_keyed += 1;
                    json!({"type": "object", "properties": keys, "x-blastfurnace-shape": "keys"})
                };
                ok.insert(
                    "content".into(),
                    json!({"application/json": {"schema": schema}}),
                );
            } else if ret.contains("Html<") {
                ok.insert(
                    "content".into(),
                    json!({"text/html": {"schema": {"type": "string"}}}),
                );
            } else if ret == "String" || ret == "&'static str" {
                ok.insert(
                    "content".into(),
                    json!({"text/plain": {"schema": {"type": "string"}}}),
                );
            } else {
                ok.insert(
                    "description".into(),
                    json!("Success; the answer's type is set by the handler (see `x-blastfurnace-handler`)"),
                );
            }
            let mut responses = Map::new();
            responses.insert("200".into(), Value::Object(ok));
            if auth != "public" {
                responses.insert(
                    "401".into(),
                    json!({"$ref": "#/components/responses/Error"}),
                );
            }
            responses.insert(
                "4XX".into(),
                json!({"$ref": "#/components/responses/Error"}),
            );
            op.insert("responses".into(), Value::Object(responses));
            entry.insert(method, Value::Object(op));
        }
    }
    cov.paths = paths.len();
    let description = format!(
        "The HTTP API of the Blastfurnace reference server, generated from its Rust \
source (crates/blastfurnace-server/src) by `blastfurnace-conformance --openapi`. \
Don't edit it by hand: regenerate it with \
`BLASTFURNACE_WRITE_DOCS=1 cargo test -p blastfurnace-conformance --test openapi`.\n\n\
What is typed and what is loose: {ops} operations on {paths} paths. Of {bodies} \
request bodies, {bt} are typed from the handler's `Json<…>`/`Form<…>` struct and \
its serde attributes; the rest (`Json<Value>`, raw bytes, text) are marked \
`x-blastfurnace-shape: loose` and described in the linked protocol section \
(`externalDocs`). Of {qs} query extractors, {qt} are typed. Answers are built \
with `json!`, so {rk} of {jr} JSON answers list the top-level keys the handler \
(or the one function it hands the answer to) returns (`x-blastfurnace-shape: keys`; none marked required, types only where \
the value is a literal); the others are loose. `x-blastfurnace-auth` says how a \
route is signed in to: `public`, `bearer` (a session token from /v1/login or \
/v1/register), `admin` (an admin's session token or admin key), `token` \
(another bearer token: an app's, an integration's or an interaction's), \
`server-signature` (federation's signed server-to-server requests, spec §14), \
`webhook-signature` (an HMAC of the body with the hook's secret, \
`x-blastfurnace-signature`, or a provider's signature or secret header) or \
`counter-token`.\n\nEach release freezes this file as openapi-<version>.json; \
scripts/release.sh fails when the API breaks against the previous one \
(`blastfurnace-conformance --openapi-diff`).",
        ops = cov.operations,
        paths = cov.paths,
        bodies = cov.bodies,
        bt = cov.bodies_typed,
        qs = cov.queries,
        qt = cov.queries_typed,
        rk = cov.responses_keyed,
        jr = cov.json_responses,
    );
    let spec = json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Blastfurnace reference server",
            "version": version,
            "description": description,
            "license": {"name": "AGPL-3.0-or-later", "identifier": "AGPL-3.0-or-later"},
        },
        "externalDocs": {
            "description": "HTTP reference and the protocol documents",
            "url": "http-api.md",
        },
        "tags": tags.iter().map(|t| json!({"name": t})).collect::<Vec<_>>(),
        "paths": paths,
        "components": {
            "schemas": schemas.components,
            "securitySchemes": {
                "bearer": {
                    "type": "http",
                    "scheme": "bearer",
                    "description": "A session token from /v1/login or /v1/register; admin routes also take an admin key (bfadm_…).",
                },
            },
            "responses": {
                "Error": {
                    "description": "An error, with a message for people",
                    "content": {"application/json": {"schema": {
                        "type": "object",
                        "properties": {"error": {"type": "string"}},
                        "required": ["error"],
                    }}},
                },
            },
        },
    });
    (spec, cov)
}

/// The description as committed: pretty JSON with a final newline.
pub fn to_text(spec: &Value) -> String {
    serde_json::to_string_pretty(spec).expect("JSON") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_and_brackets() {
        let s = r#"f("a)", '(', 'x, r"(", b) + 1"#;
        assert_eq!(matching(s, 1), Some(s.len() - 5));
        assert_eq!(
            split_top("a: Vec<u8, X>, b: (u8, u8)"),
            vec!["a: Vec<u8, X>", "b: (u8, u8)"]
        );
        assert_eq!(
            ty_parts("axum::Json<Vec<Foo>>"),
            ("Json".into(), vec!["Vec<Foo>".into()])
        );
        assert_eq!(rename("client_id", Some("camelCase"), false), "clientId");
        assert_eq!(
            rename("NeedsReview", Some("snake_case"), true),
            "needs_review"
        );
    }

    #[test]
    fn keys_of_returned_objects() {
        let body = r#"{ if x { return Err(Json(json!({"error": "no"}))) }
            Ok(Json(json!({ "ok": true, "id": id, "n": 3, "name": format!("x{y}"), "nested": {"a": 1} }))) }"#;
        let k = response_keys(body);
        assert_eq!(
            k.keys().cloned().collect::<Vec<_>>(),
            ["id", "n", "name", "nested", "ok"]
        );
        assert_eq!(k["ok"], json!({"type": "boolean"}));
        assert_eq!(k["id"], json!({}));
    }
}
