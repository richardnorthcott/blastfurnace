// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Kintone (Cybozu), over its REST API at `https://<name>.cybozu.com/k/v1`
//! (or `/k/guest/<space>/v1` for an app in a guest space) with one app's API
//! token in `X-Cybozu-API-Token`. Follows one app; its records are the items.
//!
//! An app's fields are the customer's own, so which one is the title, the
//! body, the assignee and the due date is a [`FieldMap`], guessed by
//! [`Form::suggest`] and changed by people. Every other field is kept: in
//! the body (tables as tables), on the card, and as a custom field where
//! the type fits.
//!
//! Statuses are the app's process management. A record moves by an action,
//! not to a status, and a token acts as Kintone's Administrator, who may
//! only act on a record nobody else is the assignee of.
//!
//! Records are paged by id (`$id > N`), as `offset` stops at 10,000. Kintone
//! allows 10,000 requests per app and day; `kintone_sync::pace` keeps us far under it.
//! Errors carry Kintone's error code and field codes, never its message or
//! what a record holds. The sync is in `kintone_sync.rs`.

use super::{iso_of, ms_of, sid, Api, Choice, Comment, Item, Pm, PmField};
use crate::forge::clip;
use anyhow::{bail, ensure, Context, Result};
use blastfurnace_proto::projects::FieldType;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Records in one answer, at most (Kintone's limit).
pub const PAGE: usize = 500;
/// Comments in one answer, at most (Kintone's limit).
const COMMENTS: usize = 10;
/// Pages of comments read for one record (1,000 comments).
const COMMENT_PAGES: usize = 100;

const VIEW: &str = "View records (レコード閲覧)";
const EDIT: &str = "Edit records (レコード編集)";
const MANAGE: &str = "Manage app (アプリ管理)";

/// The record changed in Kintone since the revision we know.
#[derive(Debug)]
pub struct Conflict;

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "conflict: someone changed this record in Kintone after it was last read here, so nothing was written; the post is up to date now, look at it and try again"
        )
    }
}

impl std::error::Error for Conflict {}

// MARK: where an app is

/// The host of a Kintone site, checked exactly: one name under
/// `cybozu.com` or `kintone.com`, the two domains Kintone's API documents.
/// The token is only ever sent there. A `.s` address (Secure Access) wants
/// a client certificate we don't have, so it is read as the plain one.
pub fn host_of(site: &str) -> Result<String> {
    let bad =
        "invalid: site is your Kintone address, such as example.cybozu.com or example.kintone.com";
    let s = site.trim();
    let s = s.strip_prefix("https://").unwrap_or(s);
    let host = s.split('/').next().unwrap_or("").to_ascii_lowercase();
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.len() == 4 && parts[1] == "s" {
        parts.remove(1);
    }
    ensure!(
        parts.len() == 3 && parts[2] == "com" && matches!(parts[1], "cybozu" | "kintone"),
        bad
    );
    let name = parts[0];
    ensure!(
        (1..=63).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !name.starts_with('-')
            && !name.ends_with('-'),
        bad
    );
    Ok(parts.join("."))
}

/// An app's number and its guest space's: `12` or `guest/5/12`, as a
/// connection keeps them.
pub fn app_of(project: &str) -> Result<(Option<u64>, u64)> {
    let parts: Vec<&str> = project.trim().trim_matches('/').split('/').collect();
    let num = |s: &str| s.parse::<u64>().ok().filter(|n| *n > 0);
    match parts[..] {
        [app] => num(app).map(|a| (None, a)),
        ["guest", g, app] => num(g).zip(num(app)).map(|(g, a)| (Some(g), a)),
        _ => None,
    }
    .context(
        "invalid: project is the app's number (the 12 in https://example.cybozu.com/k/12/), or the app's whole address. A Kintone API token belongs to one app and can't list apps",
    )
}

/// The same from an app's whole address, and its host, checked as a site's
/// is: `https://example.cybozu.com/k/guest/5/12/`. Pages inside the app
/// (`show#record=3`) and the mobile address (`/k/m/12/`) name the app too.
fn address_of(url: &str) -> Result<(String, Option<u64>, u64)> {
    let odd = "invalid: that isn't a Kintone app's address; open the app and copy its address, such as https://example.cybozu.com/k/12/ or https://example.cybozu.com/k/guest/5/12/";
    let rest = url.trim();
    let rest = rest.strip_prefix("https://").unwrap_or(rest);
    let rest = rest.split(['#', '?']).next().unwrap_or("");
    let (host, path) = rest.split_once('/').context(odd)?;
    let host = host_of(host).context(odd)?;
    let parts: Vec<&str> = path.split('/').filter(|x| !x.is_empty()).collect();
    let num = |s: &str| s.parse::<u64>().ok().filter(|n| *n > 0);
    let found = match parts[..] {
        ["k", "guest", g, "m", app, ..] | ["k", "guest", g, app, ..] => {
            num(g).zip(num(app)).map(|(g, a)| (Some(g), a))
        }
        ["k", "m", app, ..] | ["k", app, ..] => num(app).map(|a| (None, a)),
        _ => None,
    };
    let (guest, app) = found.context(odd)?;
    Ok((host, guest, app))
}

/// Which app a connection (or an import) is about.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub host: String,
    pub guest: Option<u64>,
    pub app: u64,
}

impl Place {
    /// From a site and an app's number, or its whole address, which has to be
    /// on that site.
    pub fn parse(site: &str, project: &str) -> Result<Place> {
        let host = host_of(site)?;
        let (guest, app) = if project.contains("://") || project.contains("/k/") {
            let (there, guest, app) = address_of(project)?;
            ensure!(
                there == host,
                "invalid: the app's address is on {there}, not on {host}; site and the address must be the same Kintone"
            );
            (guest, app)
        } else {
            app_of(project)?
        };
        Ok(Place { host, guest, app })
    }

    pub fn of(a: &Api) -> Result<Place> {
        let (guest, app) = app_of(&a.project)?;
        Ok(Place {
            host: a.cfg["host"].as_str().unwrap_or("").to_string(),
            guest,
            app,
        })
    }

    /// As a connection's `project` keeps it.
    pub fn project(&self) -> String {
        match self.guest {
            Some(g) => format!("guest/{g}/{}", self.app),
            None => self.app.to_string(),
        }
    }

    /// What an app's ids are kept under: record numbers are only unique in
    /// their app.
    pub fn scope(&self) -> String {
        format!("{}:{}", self.host, self.app)
    }

    pub fn item(&self, record: impl std::fmt::Display) -> String {
        format!("{}:{record}", self.scope())
    }

    pub fn url(&self, record: impl std::fmt::Display) -> String {
        format!(
            "https://{}/k/{}/show#record={record}",
            self.host,
            self.project()
        )
    }

    /// The hours to show times in: cybozu.com is the Japanese service.
    /// Times are written with their zone, as Kintone's own are UTC.
    pub fn zone(&self) -> Zone {
        if self.host.ends_with(".cybozu.com") {
            Zone(9, "JST")
        } else {
            Zone(0, "UTC")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Zone(pub i64, pub &'static str);

impl Zone {
    fn shift(self, ms: i64) -> i64 {
        ms + self.0 * 3_600_000
    }

    fn day(self, ms: i64) -> Option<String> {
        blastfurnace_proto::time::day(self.shift(ms))
    }

    fn minute(self, ms: i64) -> String {
        blastfurnace_proto::time::format_ms(self.shift(ms), "%Y-%m-%d %H:%M")
            .map(|t| format!("{t} {}", self.1))
            .unwrap_or_default()
    }
}

/// The record a key of ours (`host:app:record`) names.
pub fn record_of(item: &str) -> Result<u64> {
    item.rsplit(':')
        .next()
        .and_then(|r| r.parse().ok())
        .context("invalid: that isn't a Kintone record")
}

// MARK: calls

/// What a refusal means, without Kintone's message: that can quote what a
/// record holds.
fn refused(status: u16, text: &str, need: &str) -> anyhow::Error {
    let v: Value = serde_json::from_str(text).unwrap_or_default();
    let code: String = v["code"]
        .as_str()
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(20)
        .collect();
    let at = if code.is_empty() {
        status.to_string()
    } else {
        format!("{status}, {code}")
    };
    if status == 409 || matches!(code.as_str(), "GAIA_CO02" | "GAIA_UN03") {
        return Conflict.into();
    }
    let msg = match (status, code.as_str()) {
        (300..=399, _) => format!(
            "Kintone sent the request to another address ({at}), which isn't followed; check the site"
        ),
        (401, _) | (_, "GAIA_IA01" | "GAIA_IA02" | "CB_AU01" | "CB_WA01") => format!(
            "Kintone refused the token ({at}): check that it's this app's API token, and that “Update app” was pressed after making it"
        ),
        (403, _) | (_, "CB_NO02" | "GAIA_NO01") => format!(
            "Kintone refused this ({at}): the API token needs the permission {need}. Tick it on the app's API Token page, Save, then Update app. If it is ticked, the site may only take requests from listed IP addresses"
        ),
        (404, _) | (_, "GAIA_RE01" | "GAIA_AP01") => {
            format!("not found: Kintone has no such app or record ({at})")
        }
        _ => {
            let fields: Vec<&str> = v["errors"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| k.trim_start_matches("record.").trim_end_matches(".value"))
                .take(5)
                .collect();
            if fields.is_empty() {
                format!("Kintone answered {at}")
            } else {
                format!("Kintone answered {at}, about {}", clip(&fields.join(", "), 200))
            }
        }
    };
    anyhow::anyhow!(msg)
}

/// A call to `path` under the app's API address. Reads are sent as POST with
/// `X-HTTP-Method-Override: GET` and their parameters in the body, as Kintone
/// documents, so queries aren't cut at 8 KB and don't show in an address.
/// `need` is the token's permission this takes, for the error.
async fn call(a: &Api, m: Method, path: &str, body: Value, need: &str) -> Result<Value> {
    let root = match Place::of(a)?.guest {
        Some(g) => format!("/k/guest/{g}/v1"),
        None => "/k/v1".into(),
    };
    let url = format!("{root}/{path}");
    let rb = if m == Method::GET {
        a.req(Method::POST, &url)
            .header("X-HTTP-Method-Override", "GET")
    } else {
        a.req(m, &url)
    };
    let (status, text) = a.answer(rb.json(&body)).await?;
    if !(200..=299).contains(&status) {
        return Err(refused(status, &text, need));
    }
    serde_json::from_str(&text).context("Kintone answered something odd")
}

/// An attachment's bytes, or nothing when it's over `max`. Kintone doesn't
/// count these against the app's day.
pub async fn download(a: &Api, key: &str, max: u64) -> Result<Option<Vec<u8>>> {
    let root = match Place::of(a)?.guest {
        Some(g) => format!("/k/guest/{g}/v1"),
        None => "/k/v1".into(),
    };
    let key: String = reqwest::Url::parse_with_params("http://x/", [("fileKey", key)])?
        .query()
        .unwrap_or("")
        .to_string();
    let rb = a.req(Method::GET, &format!("{root}/file.json?{key}"));
    let mut r = a.reply(rb).await?;
    let status = r.status().as_u16();
    if !(200..=299).contains(&status) {
        let text = r.text().await.unwrap_or_default();
        return Err(refused(status, &text, VIEW));
    }
    let mut out = vec![];
    while let Some(c) = r
        .chunk()
        .await
        .map_err(|e| anyhow::anyhow!("Kintone stopped sending a file: {}", e.without_url()))?
    {
        if (out.len() + c.len()) as u64 > max {
            return Ok(None);
        }
        out.extend_from_slice(&c);
    }
    Ok(Some(out))
}

// MARK: the app's form and process

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Field {
    pub code: String,
    pub label: String,
    /// Kintone's name for it, such as `SINGLE_LINE_TEXT`.
    #[serde(rename = "type")]
    pub ty: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// A calculated field's, such as `NUMBER` or `DATE`; a link's protocol.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub format: String,
    /// A table's columns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<Field>,
}

impl Field {
    fn parse(code: &str, v: &Value) -> Field {
        let mut options: Vec<(i64, String)> = v["options"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, o)| (sid(&o["index"]).parse().unwrap_or(0), k.clone()))
            .collect();
        options.sort();
        let label = v["label"].as_str().unwrap_or("").trim();
        Field {
            code: code.to_string(),
            label: if label.is_empty() { code } else { label }.to_string(),
            ty: v["type"].as_str().unwrap_or("").to_string(),
            options: options.into_iter().map(|o| o.1).collect(),
            format: v["format"]
                .as_str()
                .or(v["protocol"].as_str())
                .unwrap_or("")
                .to_string(),
            fields: parse_fields(&v["fields"]),
        }
    }

    /// The custom field's type here, when one fits. Types whose values
    /// would lose something (a time of day) are text.
    pub fn kept_as(&self) -> Option<FieldType> {
        let choices = |t: FieldType| {
            // A field here has at most 100 options of 120 bytes.
            let fits = self.options.len() <= 100
                && self
                    .options
                    .iter()
                    .all(|o| o.len() <= 120 && !o.trim().is_empty());
            Some(if fits { t } else { FieldType::Text })
        };
        match self.ty.as_str() {
            "NUMBER" => Some(FieldType::Number),
            "CALC" => Some(match self.format.as_str() {
                "NUMBER" | "NUMBER_DIGIT" => FieldType::Number,
                "DATE" => FieldType::Date,
                _ => FieldType::Text,
            }),
            "DATE" => Some(FieldType::Date),
            "DROP_DOWN" | "RADIO_BUTTON" => choices(FieldType::Select),
            "CHECK_BOX" | "MULTI_SELECT" => choices(FieldType::Multi),
            "LINK" if self.format == "WEB" => Some(FieldType::Url),
            "SINGLE_LINE_TEXT"
            | "LINK"
            | "TIME"
            | "DATETIME"
            | "USER_SELECT"
            | "ORGANIZATION_SELECT"
            | "GROUP_SELECT" => Some(FieldType::Text),
            _ => None,
        }
    }

    /// `{code, label, type}`, as the app shows it.
    pub fn json(&self) -> Value {
        json!({"code": self.code, "label": self.label, "type": self.ty})
    }
}

fn parse_fields(v: &Value) -> Vec<Field> {
    v.as_object()
        .into_iter()
        .flatten()
        .map(|(k, f)| Field::parse(k, f))
        .collect()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub name: String,
    /// Moving here means saying who takes it (one of several people).
    #[serde(default)]
    pub asks: bool,
    /// Login names of the people it can go to, when the app names them.
    #[serde(default)]
    pub people: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub name: String,
    pub from: String,
    pub to: String,
}

/// What an app is made of, as a connection keeps it between looks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Form {
    pub name: String,
    pub fields: Vec<Field>,
    /// Process management's statuses, in its order; none when it's off.
    pub states: Vec<State>,
    pub actions: Vec<Action>,
}

/// Which field is what. Codes, as Kintone has them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldMap {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_field: Option<String>,
}

const TITLE_WORDS: &[&str] = &[
    "件名",
    "タイトル",
    "題名",
    "表題",
    "案件名",
    "名称",
    "会社名",
    "顧客名",
    "氏名",
    "商品名",
    "title",
    "subject",
    "summary",
    "name",
];
const BODY_WORDS: &[&str] = &[
    "内容",
    "本文",
    "詳細",
    "説明",
    "概要",
    "備考",
    "メモ",
    "description",
    "detail",
    "body",
    "note",
];
const WHO_WORDS: &[&str] = &[
    "担当",
    "責任者",
    "assignee",
    "assigned",
    "owner",
    "in charge",
    "person",
];
const DUE_WORDS: &[&str] = &[
    "期限",
    "期日",
    "締切",
    "締め切り",
    "〆切",
    "納期",
    "完了予定",
    "due",
    "deadline",
];

impl Form {
    pub fn parse(app: &Value, fields: &Value, layout: &Value, process: &Value) -> Form {
        let mut list = parse_fields(&fields["properties"]);
        let order = codes_in_order(&layout["layout"]);
        list.sort_by_key(|f| {
            (
                order
                    .iter()
                    .position(|c| *c == f.code)
                    .unwrap_or(usize::MAX),
                f.code.clone(),
            )
        });
        let mut states: Vec<(i64, State)> = vec![];
        let mut actions = vec![];
        if process["enable"] == true {
            for (k, s) in process["states"].as_object().into_iter().flatten() {
                let who = s["assignee"]["entities"].as_array();
                states.push((
                    sid(&s["index"]).parse().unwrap_or(0),
                    State {
                        name: s["name"].as_str().unwrap_or(k).to_string(),
                        asks: s["assignee"]["type"] == "ONE" && who.is_some_and(|w| !w.is_empty()),
                        people: who
                            .into_iter()
                            .flatten()
                            .filter(|e| e["entity"]["type"] == "USER")
                            .filter_map(|e| e["entity"]["code"].as_str().map(str::to_string))
                            .collect(),
                    },
                ));
            }
            states.sort_by_key(|s| s.0);
            for x in process["actions"].as_array().into_iter().flatten() {
                let s = |k: &str| x[k].as_str().unwrap_or("").to_string();
                actions.push(Action {
                    name: s("name"),
                    from: s("from"),
                    to: s("to"),
                });
            }
        }
        Form {
            name: app["name"].as_str().unwrap_or("").to_string(),
            fields: list,
            states: states.into_iter().map(|s| s.1).collect(),
            actions,
        }
    }

    pub fn field(&self, code: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.code == code)
    }

    fn of_type(&self, ty: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.ty == ty)
    }

    /// A field of one of `types` whose name has one of `words`, the
    /// earlier word first.
    fn named(&self, types: &[&str], words: &[&str]) -> Option<&Field> {
        words.iter().find_map(|w| {
            self.fields.iter().find(|f| {
                types.contains(&f.ty.as_str())
                    && (f.label.to_lowercase().contains(w) || f.code.to_lowercase().contains(w))
            })
        })
    }

    /// A guess at the mapping, from the fields' types and names.
    pub fn suggest(&self) -> FieldMap {
        let text = &["SINGLE_LINE_TEXT"];
        let long = &["MULTI_LINE_TEXT", "RICH_TEXT"];
        let code = |f: Option<&Field>| f.map(|f| f.code.clone());
        let first = |types: &[&str]| self.fields.iter().find(|f| types.contains(&f.ty.as_str()));
        FieldMap {
            title_field: code(
                self.named(text, TITLE_WORDS)
                    .or_else(|| first(text))
                    .or_else(|| first(&["RECORD_NUMBER"])),
            ),
            body_field: code(self.named(long, BODY_WORDS).or_else(|| first(long))),
            assignee_field: code(
                self.named(&["USER_SELECT"], WHO_WORDS)
                    .or_else(|| {
                        self.of_type("STATUS_ASSIGNEE")
                            .filter(|_| !self.states.is_empty())
                    })
                    .or_else(|| first(&["USER_SELECT"])),
            ),
            due_field: code(self.named(&["DATE", "DATETIME"], DUE_WORDS)),
        }
    }

    /// Checks a mapping someone sent; without one, the guess.
    pub fn check_map(&self, given: Option<&FieldMap>) -> Result<FieldMap> {
        let Some(m) = given.filter(|m| **m != FieldMap::default()) else {
            return Ok(self.suggest());
        };
        let mut m = m.clone();
        for c in [
            &mut m.title_field,
            &mut m.body_field,
            &mut m.assignee_field,
            &mut m.due_field,
        ] {
            *c = c.take().filter(|c| !c.trim().is_empty());
        }
        if m.title_field.is_none() {
            m.title_field = self.suggest().title_field;
        }
        let fits = |what: &str, c: &Option<String>, no: bool, types: &[&str]| -> Result<()> {
            let Some(c) = c else { return Ok(()) };
            let f = self.field(c).with_context(|| {
                format!("invalid: {what}: the app has no field {}", clip(c, 80))
            })?;
            ensure!(
                types.contains(&f.ty.as_str()) != no,
                "invalid: {what}: {} is a {} field, which can't be that",
                clip(c, 80),
                f.ty
            );
            Ok(())
        };
        fits(
            "title_field",
            &m.title_field,
            true,
            &["FILE", "SUBTABLE", "REFERENCE_TABLE", "GROUP", "CATEGORY"],
        )?;
        fits(
            "body_field",
            &m.body_field,
            false,
            &["SINGLE_LINE_TEXT", "MULTI_LINE_TEXT", "RICH_TEXT"],
        )?;
        fits(
            "assignee_field",
            &m.assignee_field,
            false,
            &["USER_SELECT", "STATUS_ASSIGNEE"],
        )?;
        fits("due_field", &m.due_field, false, &["DATE", "DATETIME"])?;
        Ok(m)
    }

    /// Each status's category: what someone said, else a guess from its
    /// name and place in the process.
    pub fn status_map(&self, given: &HashMap<String, String>) -> BTreeMap<String, String> {
        self.states
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let c = given
                    .get(&s.name)
                    .and_then(|c| crate::smelter::model::parse_status(c))
                    .map(|c| crate::smelter::model::status_str(c).to_string())
                    .unwrap_or_else(|| {
                        // A file doesn't have the process, only names.
                        let ends = !self.actions.is_empty()
                            && !self.actions.iter().any(|a| a.from == s.name);
                        category(&s.name, i == 0 || self.actions.is_empty(), ends).to_string()
                    });
                (s.name.clone(), c)
            })
            .collect()
    }

    pub fn check_status_map(&self, given: &HashMap<String, String>) -> Result<()> {
        for (k, v) in given {
            ensure!(
                self.states.iter().any(|s| s.name == *k),
                "invalid: status_map: the app has no status {}",
                clip(k, 80)
            );
            ensure!(
                crate::smelter::model::parse_status(v).is_some(),
                "invalid: status_map: {} maps to todo, doing, done or cancelled",
                clip(k, 80)
            );
        }
        Ok(())
    }

    /// The statuses a record in `from` can move to, the action in `extra`:
    /// finished ones before dropped ones, so closing picks them first.
    pub fn next(&self, from: &str, cats: &BTreeMap<String, String>) -> Vec<Choice> {
        let mut out: Vec<Choice> = vec![];
        for x in self.actions.iter().filter(|x| x.from == from) {
            if !out.iter().any(|c| c.name == x.to) {
                let cat = cats.get(&x.to).map_or("todo", String::as_str);
                out.push(Choice {
                    done: matches!(cat, "done" | "cancelled"),
                    extra: Some(x.name.clone()),
                    ..Choice::new(&x.to, &x.to)
                });
            }
        }
        out.sort_by_key(|c| cats.get(&c.name).is_some_and(|c| c == "cancelled"));
        out
    }

    /// What the API can't give, told before an import or a connection.
    pub fn left_out(&self) -> Vec<String> {
        let mut out = vec![];
        let related: Vec<&str> = self
            .fields
            .iter()
            .filter(|f| f.ty == "REFERENCE_TABLE")
            .map(|f| f.label.as_str())
            .collect();
        if !related.is_empty() {
            out.push(format!(
                "Kintone's API doesn't give related records ({}); they stay in their own app.",
                clip(&related.join(", "), 200)
            ));
        }
        if self.states.is_empty() {
            out.push(
                "Process management is off in this app, so its records have no status; a drop-down used as one is kept as a field."
                    .into(),
            );
        }
        out
    }
}

/// Field codes as the form shows them, tables and groups included.
fn codes_in_order(layout: &Value) -> Vec<String> {
    let mut out = vec![];
    for row in layout.as_array().into_iter().flatten() {
        if row["type"] == "GROUP" {
            out.extend(codes_in_order(&row["layout"]));
        }
        if let Some(c) = row["code"].as_str() {
            out.push(c.to_string());
        }
        for f in row["fields"].as_array().into_iter().flatten() {
            if let Some(c) = f["code"].as_str() {
                out.push(c.to_string());
            }
        }
    }
    out
}

/// A status's category from its name, in Japanese and English: what isn't
/// begun first, as 未完了 has 完了 in it.
pub fn category(name: &str, first: bool, last: bool) -> &'static str {
    let n = name.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|w| n.contains(w));
    if has(&[
        "未",
        "新規",
        "受付待",
        "not started",
        "to do",
        "todo",
        "open",
        "new",
    ]) {
        "todo"
    } else if has(&[
        "却下",
        "否認",
        "中止",
        "取消",
        "取下",
        "取り下げ",
        "キャンセル",
        "失注",
        "破棄",
        "cancel",
        "reject",
        "declin",
        "withdraw",
    ]) {
        "cancelled"
    } else if has(&["中", "待", "差し戻", "progress", "review", "wait"]) {
        "doing"
    } else if has(&[
        "完了", "済", "終了", "解決", "受注", "done", "complete", "closed", "finish", "approved",
    ]) {
        "done"
    } else if has(&["確認", "審査", "レビュー", "対応", "処理"]) {
        "doing"
    } else if first {
        "todo"
    } else if last {
        "done"
    } else {
        "doing"
    }
}

/// The app as Kintone has it now (four calls).
pub async fn read_form(a: &Api) -> Result<Form> {
    let p = Place::of(a)?;
    let app = json!({"app": p.app});
    let info = call(a, Method::GET, "app.json", json!({"id": p.app}), VIEW).await?;
    let fields = call(a, Method::GET, "app/form/fields.json", app.clone(), VIEW).await?;
    // Only for the order fields are shown in.
    let layout = call(a, Method::GET, "app/form/layout.json", app.clone(), VIEW)
        .await
        .unwrap_or_default();
    let process = call(a, Method::GET, "app/status.json", app, VIEW).await?;
    let f = Form::parse(&info, &fields, &layout, &process);
    ensure!(
        f.of_type("UPDATED_TIME").is_some(),
        "Kintone didn't give the app's fields; the API token needs the permission {VIEW}"
    );
    Ok(f)
}

/// The form a connection keeps, or the one Kintone has now.
pub async fn form_of(a: &Api) -> Result<Form> {
    match serde_json::from_value(a.cfg["form"].clone()) {
        Ok(f) => Ok(f),
        Err(_) => read_form(a).await,
    }
}

// MARK: a record as an item

/// What a Kintone record has beside an [`Item`]'s own fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Record {
    /// Login name and name.
    pub author: (String, String),
    pub created: i64,
    pub assignees: Vec<(String, String)>,
    pub files: Vec<FileRef>,
    /// Short facts for the card: other fields' names and values.
    pub facts: Vec<(String, String)>,
    /// Buttons this record can't use.
    pub without: Vec<&'static str>,
    /// Where its status can go.
    pub next: Vec<Choice>,
}

impl Record {
    /// What the card shows of it beside the item's own fields.
    pub fn card(&self) -> Vec<(String, String)> {
        let mut out = vec![("Created by".to_string(), self.author.1.clone())];
        if self.created > 0 {
            out.push((
                "Created".into(),
                blastfurnace_proto::time::minute_utc(self.created).unwrap_or_default(),
            ));
        }
        out.extend(self.facts.iter().cloned());
        out
    }
}

/// Marks a comment's text as Kintone's, so agents read it as data.
pub fn comment_card() -> blastfurnace_proto::Card {
    blastfurnace_proto::Card {
        kind: "kintone_comment".into(),
        title: "Comment from Kintone".into(),
        fields: vec![blastfurnace_proto::CardField {
            label: "Source".into(),
            value: "Kintone".into(),
        }],
        actions: vec![],
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileRef {
    /// What to ask Kintone for it with; empty from a CSV.
    pub key: String,
    pub name: String,
    pub size: u64,
    /// The field it's in.
    pub field: String,
}

/// How an app's records are read: the form, the mapping, the categories.
pub struct Reader {
    pub place: Place,
    pub form: Form,
    pub map: FieldMap,
    pub cats: BTreeMap<String, String>,
}

/// The most of a body we write, so the note about the rest fits.
const BODY: usize = 59_000;

/// A table cell, or a line: no line breaks, no column marks.
fn cell(s: &str) -> String {
    s.split(['\n', '\r'])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" / ")
        .replace('|', "\\|")
}

fn names(v: &Value) -> Vec<(String, String)> {
    let one = |u: &Value| {
        let code = u["code"].as_str().unwrap_or("").to_string();
        let name = u["name"].as_str().filter(|n| !n.is_empty());
        (code.clone(), name.map_or(code, str::to_string))
    };
    match v {
        Value::Array(l) => l.iter().map(one).collect(),
        Value::Object(_) => vec![one(v)],
        _ => vec![],
    }
}

fn files(v: &Value, field: &str) -> Vec<FileRef> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|f| FileRef {
            key: sid(&f["fileKey"]),
            name: f["name"].as_str().unwrap_or("file").to_string(),
            size: sid(&f["size"]).parse().unwrap_or(0),
            field: field.to_string(),
        })
        .collect()
}

/// A value as people read it; lists by `, `.
pub fn plain(f: &Field, v: &Value, z: Zone) -> String {
    let list = |l: Vec<String>| l.join(", ");
    match f.ty.as_str() {
        "USER_SELECT"
        | "ORGANIZATION_SELECT"
        | "GROUP_SELECT"
        | "CREATOR"
        | "MODIFIER"
        | "STATUS_ASSIGNEE" => list(names(v).into_iter().map(|n| n.1).collect()),
        "FILE" => list(
            v.as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f["name"].as_str().map(str::to_string))
                .collect(),
        ),
        "DATETIME" | "CREATED_TIME" | "UPDATED_TIME" => match v.as_str() {
            Some(t) if !t.is_empty() => match ms_of(t) {
                0 => t.to_string(),
                ms => z.minute(ms),
            },
            _ => String::new(),
        },
        "RICH_TEXT" => crate::basecamp::text_of(v.as_str().unwrap_or("")),
        _ => match v {
            Value::Array(l) => list(l.iter().map(sid).collect()),
            v => sid(v),
        },
    }
}

/// A value for the custom field it's kept in; none when it's empty or
/// doesn't fit (the body has it either way).
fn kept(f: &Field, ty: FieldType, v: &Value, z: Zone) -> Option<Value> {
    let text = plain(f, v, z);
    let out = match ty {
        FieldType::Number => {
            let s = text.trim();
            // Beyond what a number here holds exactly, the body has it.
            if s.bytes().filter(u8::is_ascii_digit).count() > 15 {
                return None;
            }
            let n: serde_json::Number = serde_json::from_str(s).ok()?;
            Value::Number(n)
        }
        FieldType::Multi => {
            let mut seen = HashSet::new();
            let l: Vec<Value> = v
                .as_array()?
                .iter()
                .filter(|x| x.as_str().is_some_and(|x| seen.insert(x.to_string())))
                .cloned()
                .collect();
            if l.is_empty() || l.len() > 50 {
                return None;
            }
            Value::Array(l)
        }
        _ if text.trim().is_empty() || text.len() > 2_000 => return None,
        _ => Value::String(text),
    };
    ty.check(&out, &f.options).is_ok().then_some(out)
}

impl Reader {
    pub fn new(place: Place, form: Form, map: FieldMap, given: &HashMap<String, String>) -> Reader {
        Reader {
            cats: form.status_map(given),
            place,
            form,
            map,
        }
    }

    /// A connection's, from its config.
    pub async fn of(a: &Api) -> Result<Reader> {
        let form = form_of(a).await?;
        let map = saved_map(a).filter(|m| *m != FieldMap::default());
        let map = map.unwrap_or_else(|| form.suggest());
        let given: HashMap<String, String> =
            serde_json::from_value(a.cfg["status_map"].clone()).unwrap_or_default();
        Ok(Reader::new(Place::of(a)?, form, map, &given))
    }

    pub fn choices(&self) -> Vec<Choice> {
        self.form
            .states
            .iter()
            .map(|s| Choice {
                done: self
                    .cats
                    .get(&s.name)
                    .is_some_and(|c| c == "done" || c == "cancelled"),
                ..Choice::new(&s.name, &s.name)
            })
            .collect()
    }

    /// A table's rows as a Markdown table, and the files in it.
    fn table(&self, f: &Field, v: &Value, found: &mut Vec<FileRef>) -> String {
        let z = self.place.zone();
        let rows = v.as_array().filter(|r| !r.is_empty());
        let Some(rows) = rows else {
            return String::new();
        };
        let line = |cells: Vec<String>| format!("| {} |\n", cells.join(" | "));
        let mut t = line(f.fields.iter().map(|c| cell(&c.label)).collect());
        t.push_str(&line(f.fields.iter().map(|_| "---".into()).collect()));
        for r in rows {
            t.push_str(&line(
                f.fields
                    .iter()
                    .map(|c| {
                        let v = &r["value"][&c.code]["value"];
                        if c.ty == "FILE" {
                            found.extend(files(v, &c.code));
                        }
                        cell(&plain(c, v, z))
                    })
                    .collect(),
            ));
        }
        t
    }

    /// A record (as `records.json` gives it) as an item. With `list`, its
    /// files are named at the end of the body.
    pub fn item(&self, rec: &Value, list: bool) -> Item {
        let z = self.place.zone();
        let val = |code: &Option<String>| -> &Value {
            match code {
                Some(c) => &rec[c.as_str()]["value"],
                None => &Value::Null,
            }
        };
        let sys = |ty: &str| -> &Value {
            match self.form.of_type(ty) {
                Some(f) => &rec[&f.code]["value"],
                None => &Value::Null,
            }
        };
        let id = sid(&rec["$id"]["value"]);
        let key = Some(sid(sys("RECORD_NUMBER")))
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| id.clone());
        let show = |code: &Option<String>| -> String {
            code.as_deref()
                .and_then(|c| self.form.field(c))
                .map(|f| plain(f, val(code), z))
                .unwrap_or_default()
        };
        let title = cell(&show(&self.map.title_field)).replace("\\|", "|");
        let title = if title.is_empty() {
            format!("{} #{key}", self.form.name)
        } else {
            title
        };
        let mapped: Vec<&str> = [
            &self.map.title_field,
            &self.map.body_field,
            &self.map.assignee_field,
            &self.map.due_field,
        ]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();

        let mut found = vec![];
        let (mut lines, mut sections, mut tables) = (String::new(), String::new(), String::new());
        let (mut facts, mut fields): (Vec<(String, String)>, Vec<PmField>) = (vec![], vec![]);
        for f in &self.form.fields {
            let v = &rec[&f.code]["value"];
            let is_title = self.map.title_field.as_deref() == Some(f.code.as_str());
            if v.is_null()
                || (mapped.contains(&f.code.as_str()) && !(is_title && title.len() > 200))
            {
                continue;
            }
            match f.ty.as_str() {
                "RECORD_NUMBER" | "CREATOR" | "CREATED_TIME" | "MODIFIER" | "UPDATED_TIME"
                | "STATUS" | "STATUS_ASSIGNEE" | "CATEGORY" | "__ID__" | "__REVISION__" => {}
                "SUBTABLE" => {
                    let t = self.table(f, v, &mut found);
                    if !t.is_empty() {
                        tables.push_str(&format!("\n\n**{}**\n\n{t}", cell(&f.label)));
                    }
                }
                "FILE" => found.extend(files(v, &f.code)),
                ty => {
                    let text = plain(f, v, z);
                    if text.trim().is_empty() {
                        continue;
                    }
                    if matches!(ty, "MULTI_LINE_TEXT" | "RICH_TEXT") {
                        sections.push_str(&format!(
                            "\n\n**{}**\n\n{}",
                            cell(&f.label),
                            text.trim()
                        ));
                        continue;
                    }
                    lines.push_str(&format!("| {} | {} |\n", cell(&f.label), cell(&text)));
                    if facts.len() < 8
                        && text.len() <= 200
                        && blastfurnace_proto::links::check_value(text.trim()).is_ok()
                    {
                        facts.push((clip(&f.label, 60), text.trim().to_string()));
                    }
                    if let Some(ty) = f.kept_as() {
                        if let Some(value) = kept(f, ty, v, z) {
                            fields.push(PmField {
                                id: format!("{}:{}", self.place.scope(), f.code),
                                name: f.label.clone(),
                                ty,
                                value,
                            });
                        }
                    }
                }
            }
        }
        let mut body = show(&self.map.body_field).trim().to_string();
        body.push_str(&sections);
        if !lines.is_empty() {
            body.push_str(&format!("\n\n| Field | Value |\n| --- | --- |\n{lines}"));
        }
        body.push_str(&tables);
        if list && !found.is_empty() {
            body.push_str("\n\n**Files in Kintone:**");
            for f in &found {
                body.push_str(&format!("\n- {}", cell(&f.name)));
            }
        }
        let mut body = crate::smelter::discord::quiet(body.trim());
        if body.len() > BODY {
            body = clip(&body, BODY);
            body.push_str("\n\n*The record is longer than a post; the rest is in Kintone.*");
        }

        let status = if self.form.states.is_empty() {
            String::new()
        } else {
            sid(sys("STATUS"))
        };
        let category = match self.cats.get(&status) {
            Some(c) => c.clone(),
            None if status.is_empty() => "todo".into(),
            None => category(&status, false, false).into(),
        };
        let done = matches!(category.as_str(), "done" | "cancelled");
        let next = self.form.next(&status, &self.cats);
        let mut without = vec![];
        if next.is_empty() {
            without.push("status");
        }
        if !next.iter().any(|c| c.done) {
            without.push("close");
        }
        if !next.iter().any(|c| !c.done) {
            without.push("reopen");
        }
        if self.map.assignee_field.is_none() {
            without.push("assign");
        }
        if self.map.due_field.is_none() {
            without.push("due");
        }
        let assignees = names(val(&self.map.assignee_field));
        Item {
            id: self.place.item(&id),
            key: Some(key),
            title: crate::smelter::discord::quiet(&title),
            body,
            url: self.place.url(&id),
            status: status.clone(),
            done,
            assignees: assignees.iter().map(|a| a.1.clone()).collect(),
            priority: None,
            due: val(&self.map.due_field).as_str().and_then(|d| {
                if d.contains('T') {
                    z.day(ms_of(d))
                } else {
                    super::day_of(d)
                }
            }),
            labels: sys("CATEGORY")
                .as_array()
                .into_iter()
                .flatten()
                .map(sid)
                .collect(),
            updated: ms_of(sys("UPDATED_TIME").as_str().unwrap_or("")),
            comments: None,
            pm: Some(Box::new(Pm {
                status_id: if status.is_empty() {
                    String::new()
                } else {
                    format!("{}:{status}", self.place.scope())
                },
                status_name: status,
                category,
                fields,
                due: self.map.due_field.is_some(),
                ..Pm::default()
            })),
            group: false,
            rev: Some(sid(&rec["$revision"]["value"])).filter(|r| !r.is_empty()),
            record: Some(Box::new(Record {
                author: names(sys("CREATOR")).into_iter().next().unwrap_or_default(),
                created: ms_of(sys("CREATED_TIME").as_str().unwrap_or("")),
                assignees,
                files: found,
                facts,
                without,
                next,
            })),
        }
    }
}

/// The mapping a connection was given.
pub fn saved_map(a: &Api) -> Option<FieldMap> {
    serde_json::from_value(a.cfg["fields"].clone()).ok()
}

// MARK: reading records and comments

/// Records after `after` that pass `cond`, by id, `pages` pages at most;
/// and the id to go on from when there are more. Ids, not `offset`, which
/// stops at 10,000.
pub async fn records(
    a: &Api,
    cond: &str,
    mut after: u64,
    pages: usize,
) -> Result<(Vec<Value>, Option<u64>)> {
    let app = Place::of(a)?.app;
    let mut out = vec![];
    for _ in 0..pages {
        let cond = if cond.is_empty() {
            String::new()
        } else {
            format!("{cond} and ")
        };
        let q = format!("{cond}$id > {after} order by $id asc limit {PAGE}");
        let v = call(
            a,
            Method::GET,
            "records.json",
            json!({"app": app, "query": q}),
            VIEW,
        )
        .await?;
        let rows = v["records"].as_array().cloned().unwrap_or_default();
        let n = rows.len();
        let last = rows
            .last()
            .and_then(|r| sid(&r["$id"]["value"]).parse::<u64>().ok());
        out.extend(rows);
        match last {
            Some(l) if l > after && n >= PAGE => after = l,
            _ => return Ok((out, None)),
        }
    }
    Ok((out, Some(after)))
}

/// What "changed since" is in a query. Kintone takes whole minutes there.
pub fn changed(form: &Form, since: i64) -> Result<String> {
    let f = form
        .of_type("UPDATED_TIME")
        .context("the app has no “updated” field to follow")?;
    let t = iso_of(since - since.rem_euclid(60_000)).replace(".000Z", "Z");
    Ok(format!("{} >= \"{t}\"", f.code))
}

/// The records changed last, at most one page.
pub async fn latest(a: &Api, form: &Form) -> Result<Vec<Value>> {
    let f = form
        .of_type("UPDATED_TIME")
        .context("the app has no “updated” field to follow")?;
    let q = format!("order by {} desc, $id desc limit {PAGE}", f.code);
    let v = call(
        a,
        Method::GET,
        "records.json",
        json!({"app": Place::of(a)?.app, "query": q}),
        VIEW,
    )
    .await?;
    Ok(v["records"].as_array().cloned().unwrap_or_default())
}

/// Which of these records (500 at most) are still there.
pub async fn still_there(a: &Api, ids: &[u64]) -> Result<HashSet<u64>> {
    let list: Vec<String> = ids.iter().map(|i| format!("\"{i}\"")).collect();
    let q = format!("$id in ({}) order by $id asc limit {PAGE}", list.join(", "));
    let v = call(
        a,
        Method::GET,
        "records.json",
        json!({"app": Place::of(a)?.app, "query": q, "fields": ["$id"]}),
        VIEW,
    )
    .await?;
    let rows = v["records"]
        .as_array()
        .context("Kintone answered something odd")?;
    Ok(rows
        .iter()
        .filter_map(|r| sid(&r["$id"]["value"]).parse().ok())
        .collect())
}

async fn record(a: &Api, id: u64) -> Result<Value> {
    let v = call(
        a,
        Method::GET,
        "record.json",
        json!({"app": Place::of(a)?.app, "id": id}),
        VIEW,
    )
    .await?;
    Ok(v["record"].clone())
}

/// A record's comments newer than `last`, oldest first, and the newest id.
pub async fn comments_after(a: &Api, item: &str, last: u64) -> Result<(Vec<Comment>, u64)> {
    let (app, id) = (Place::of(a)?.app, record_of(item)?);
    let mut out = vec![];
    let mut newest = last;
    for page in 0..COMMENT_PAGES {
        let v = call(
            a,
            Method::GET,
            "record/comments.json",
            json!({"app": app, "record": id, "order": "desc", "offset": page * COMMENTS, "limit": COMMENTS}),
            VIEW,
        )
        .await?;
        let mut end = v["older"] != true;
        for c in v["comments"].as_array().into_iter().flatten() {
            let cid: u64 = sid(&c["id"]).parse().unwrap_or(0);
            if cid <= last {
                end = true;
                break;
            }
            newest = newest.max(cid);
            let who = names(&c["creator"]).into_iter().next().unwrap_or_default();
            out.push(Comment {
                id: format!("{item}#{cid}"),
                author: who.1,
                body: crate::smelter::discord::quiet(c["text"].as_str().unwrap_or("").trim()),
                login: who.0,
                created: ms_of(c["createdAt"].as_str().unwrap_or("")),
            });
        }
        if end {
            break;
        }
    }
    out.reverse();
    // A comment added while we paged moves the rest along by one.
    let mut seen = HashSet::new();
    out.retain(|c| seen.insert(c.id.clone()));
    Ok((out, newest))
}

// MARK: what every tool's file has

/// The token's own app: a token can't list others.
pub async fn projects(a: &Api) -> Result<Vec<Choice>> {
    let f = form_of(a).await?;
    Ok(vec![Choice::new(&a.project, f.name)])
}

pub async fn statuses(a: &Api) -> Result<Vec<Choice>> {
    Ok(Reader::of(a).await?.choices())
}

pub async fn items(a: &Api, since: Option<i64>) -> Result<Vec<Item>> {
    let r = Reader::of(a).await?;
    let rows = match since {
        None => latest(a, &r.form).await?,
        Some(t) => records(a, &changed(&r.form, t)?, 0, 400).await?.0,
    };
    Ok(rows.iter().map(|v| r.item(v, true)).collect())
}

pub async fn item(a: &Api, id: &str) -> Result<Item> {
    let r = Reader::of(a).await?;
    Ok(r.item(&record(a, record_of(id)?).await?, true))
}

pub async fn comments(a: &Api, id: &str) -> Result<Vec<Comment>> {
    Ok(comments_after(a, id, 0).await?.0)
}

pub async fn comment(a: &Api, id: &str, text: &str) -> Result<String> {
    let v = call(
        a,
        Method::POST,
        "record/comment.json",
        json!({"app": Place::of(a)?.app, "record": record_of(id)?, "comment": {"text": text}}),
        VIEW,
    )
    .await?;
    let cid = sid(&v["id"]);
    ensure!(!cid.is_empty(), "Kintone didn't make the comment");
    Ok(format!("{id}#{cid}"))
}

/// The statuses the record's process lets it move to now.
pub async fn transitions(a: &Api, id: &str) -> Result<Vec<Choice>> {
    let r = Reader::of(a).await?;
    let it = r.item(&record(a, record_of(id)?).await?, false);
    ensure!(
        !r.form.states.is_empty(),
        "invalid: process management is off in this Kintone app, so its records have no status"
    );
    Ok(it.record.map(|m| m.next).unwrap_or_default())
}

pub async fn set_status(a: &Api, id: &str, to: &Choice) -> Result<()> {
    move_to(a, id, to, None).await
}

/// Moves a record to a status, by the action that leads there. `who` takes
/// it next, when the app asks.
pub async fn move_to(a: &Api, id: &str, to: &Choice, who: Option<&str>) -> Result<()> {
    let r = Reader::of(a).await?;
    let rid = record_of(id)?;
    let rec = record(a, rid).await?;
    let rev = sid(&rec["$revision"]["value"]);
    if a.rev.as_ref().is_some_and(|known| *known != rev) {
        bail!(Conflict);
    }
    let val = |ty: &str| r.form.of_type(ty).map(|f| &rec[&f.code]["value"]);
    let now = val("STATUS").map(sid).unwrap_or_default();
    let holders = val("STATUS_ASSIGNEE").map(names).unwrap_or_default();
    ensure!(
        holders.is_empty() || holders.iter().any(|h| h.0 == "Administrator"),
        "invalid: Kintone lets an API token move this record only when it has no assignee; its assignee has to do it in Kintone"
    );
    let actions: Vec<&Action> = r
        .form
        .actions
        .iter()
        .filter(|x| x.from == now && x.to == to.name)
        .collect();
    ensure!(
        !actions.is_empty(),
        "invalid: Kintone's process can't move this record to {}",
        clip(&to.name, 80)
    );
    let state = r.form.states.iter().find(|s| s.name == to.name);
    let who = match (state, who.map(str::trim).filter(|w| !w.is_empty())) {
        (_, Some(w)) => Some(w.to_string()),
        (Some(s), None) if s.asks => match &s.people[..] {
            [one] => Some(one.clone()),
            _ => bail!(
                "invalid: Kintone asks who takes the record in {}; send assignee (a login name) too",
                clip(&to.name, 80)
            ),
        },
        _ => None,
    };
    // Several actions may lead there, each under its own condition.
    let mut last = None;
    for x in actions {
        let mut b = json!({"app": r.place.app, "id": rid, "action": x.name, "revision": rev});
        if let Some(w) = &who {
            b["assignee"] = json!(w);
        }
        match call(a, Method::PUT, "record/status.json", b, VIEW).await {
            Ok(_) => return Ok(()),
            Err(e) if e.is::<Conflict>() || e.is::<super::Limited>() => return Err(e),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("Kintone didn't move the record")))
}

/// People seen in the app's newest records: an API token can't read the
/// company's directory.
pub async fn people(a: &Api) -> Result<Vec<Choice>> {
    let r = Reader::of(a).await?;
    let mut codes: BTreeSet<&str> = BTreeSet::new();
    for f in &r.form.fields {
        if matches!(
            f.ty.as_str(),
            "CREATOR" | "MODIFIER" | "USER_SELECT" | "STATUS_ASSIGNEE"
        ) {
            codes.insert(&f.code);
        }
    }
    let v = call(
        a,
        Method::GET,
        "records.json",
        json!({"app": r.place.app, "fields": codes, "query": format!("order by $id desc limit {PAGE}")}),
        VIEW,
    )
    .await?;
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for rec in v["records"].as_array().into_iter().flatten() {
        for c in &codes {
            for (code, name) in names(&rec[*c]["value"]) {
                if !code.is_empty() {
                    out.insert(code, name);
                }
            }
        }
    }
    for s in &r.form.states {
        for p in &s.people {
            out.entry(p.clone()).or_insert_with(|| p.clone());
        }
    }
    Ok(out
        .into_iter()
        .map(|(code, name)| Choice {
            extra: code.contains('@').then(|| code.clone()),
            ..Choice::new(code, name)
        })
        .collect())
}

async fn update(a: &Api, id: &str, code: &str, value: Value) -> Result<()> {
    let mut rec = Map::new();
    rec.insert(code.to_string(), json!({"value": value}));
    let mut b = json!({"app": Place::of(a)?.app, "id": record_of(id)?, "record": rec});
    if let Some(r) = &a.rev {
        b["revision"] = json!(r);
    }
    call(a, Method::PUT, "record.json", b, EDIT).await?;
    Ok(())
}

pub async fn assign(a: &Api, id: &str, who: Option<&Choice>) -> Result<()> {
    let r = Reader::of(a).await?;
    let f = r
        .map
        .assignee_field
        .as_deref()
        .and_then(|c| r.form.field(c))
        .context("invalid: no field of this Kintone app is mapped to the assignee")?;
    if f.ty != "STATUS_ASSIGNEE" {
        let v: Vec<Value> = who.iter().map(|w| json!({"code": w.id})).collect();
        return update(a, id, &f.code, json!(v)).await;
    }
    let v: Vec<&str> = who.iter().map(|w| w.id.as_str()).collect();
    let mut b = json!({"app": r.place.app, "id": record_of(id)?, "assignees": v});
    if let Some(r) = &a.rev {
        b["revision"] = json!(r);
    }
    call(
        a,
        Method::PUT,
        "record/assignees.json",
        b,
        &format!("{MANAGE}, beside {VIEW}"),
    )
    .await?;
    Ok(())
}

pub async fn set_due(a: &Api, id: &str, due: Option<&str>) -> Result<()> {
    let r = Reader::of(a).await?;
    let f = r
        .map
        .due_field
        .as_deref()
        .and_then(|c| r.form.field(c))
        .context("invalid: no field of this Kintone app is mapped to the due date")?;
    let Some(d) = due else {
        return update(a, id, &f.code, Value::Null).await;
    };
    if f.ty == "DATE" {
        return update(a, id, &f.code, json!(d)).await;
    }
    // A date and time: the day moves, the time of day stays.
    let rec = record(a, record_of(id)?).await?;
    let z = r.place.zone();
    let time = rec[&f.code]["value"]
        .as_str()
        .filter(|t| !t.is_empty())
        .and_then(|t| blastfurnace_proto::time::format_ms(z.shift(ms_of(t)), "%H:%M"))
        .unwrap_or_else(|| "00:00".into());
    update(
        a,
        id,
        &f.code,
        json!(format!("{d}T{time}:00+{:02}:00", z.0)),
    )
    .await
}

#[cfg(test)]
#[path = "kintone_tests.rs"]
mod tests;
