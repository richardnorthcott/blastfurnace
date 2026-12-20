// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Kintone's CSV export ("Export to file"), in UTF-8 or Shift_JIS.
//!
//! The header has the fields' names. A check box or multi-choice field is a
//! column for each option, `Name[Option]`, with `1` where it's chosen. An
//! app with tables has a first column with `*` on each record's first row;
//! a record then has a row for each row of its tables, with the fields
//! outside them repeated. Several people or groups are on lines of a cell.
//! Comments are a file of their own; both can come in one ZIP.
//!
//! The file has no field types: they are read from a connection to the same
//! app when there is one, else guessed from names and values. Rows become
//! records as the API gives them, and the live connection's mapping does
//! the rest.

use super::csv::parse;
use super::kintone::Builder;
use super::model::{day_of, time_of, Bundle};
use crate::tongs::kintone::{Field, Form, Place, Reader, State};
use crate::tongs::{iso_of, Comment};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};

const NUMBER: &[&str] = &["record number", "レコード番号"];
/// Columns Kintone makes itself, by their English and Japanese names.
const SYSTEM: &[(&str, &[&str])] = &[
    ("RECORD_NUMBER", NUMBER),
    ("CREATOR", &["created by", "作成者"]),
    ("CREATED_TIME", &["created datetime", "作成日時"]),
    ("MODIFIER", &["updated by", "更新者"]),
    ("UPDATED_TIME", &["updated datetime", "更新日時"]),
    ("STATUS", &["status", "ステータス"]),
    ("STATUS_ASSIGNEE", &["assignee", "作業者"]),
    ("CATEGORY", &["categories", "カテゴリー"]),
];
const COMMENT_NUMBER: &[&str] = &["comment number", "コメント番号"];

fn is(h: &str, names: &[&str]) -> bool {
    let h = h.trim().to_lowercase();
    names.contains(&h.as_str())
}

/// A file's text: UTF-8 (with a BOM or not), else Shift_JIS.
pub(super) fn text_of(bytes: &[u8]) -> Result<String> {
    let b = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    if let Ok(s) = std::str::from_utf8(b) {
        return Ok(s.to_string());
    }
    let (s, bad) = encoding_rs::SHIFT_JIS.decode_without_bom_handling(b);
    ensure!(
        !bad,
        "invalid: the file is neither UTF-8 nor Shift_JIS; export it from Kintone in UTF-8"
    );
    Ok(s.into_owned())
}

/// `12` from `12` or `SALES-12`.
fn number(s: &str) -> Option<u64> {
    s.trim().rsplit('-').next()?.parse().ok()
}

struct Column {
    at: usize,
    code: String,
    /// For a check box's column: which option it is.
    option: Option<String>,
}

/// `Name[Option]`, when the column only ever holds `1` or nothing.
fn option_of<'a>(h: &'a str, rows: &[Vec<String>], at: usize) -> Option<(&'a str, &'a str)> {
    let (name, opt) = h.strip_suffix(']')?.split_once('[')?;
    let only = rows
        .iter()
        .filter_map(|r| r.get(at))
        .all(|v| matches!(v.trim(), "" | "1"));
    (only && !name.is_empty() && !opt.is_empty()).then_some((name, opt))
}

pub(super) fn read(
    files: Vec<Vec<u8>>,
    place: Place,
    known: Option<&Form>,
    limit: u64,
    reader: impl Fn(Place, Form) -> Result<Reader>,
) -> Result<Bundle> {
    let (mut main, mut talk): (Option<Vec<Vec<String>>>, _) = (None, vec![]);
    for f in files {
        let rows = parse(&text_of(&f)?)?;
        let Some(head) = rows.first() else { continue };
        if head.iter().any(|h| is(h, COMMENT_NUMBER)) {
            talk = rows;
        } else if main.replace(rows).is_some() {
            bail!("invalid: the ZIP has more than one app's CSV; import them one at a time");
        }
    }
    let mut rows = main.context("invalid: that isn't a Kintone CSV export")?;
    let head = rows.remove(0);
    let num = known
        .and_then(|k| k.fields.iter().find(|f| f.ty == "RECORD_NUMBER"))
        .map(|f| f.label.to_lowercase());
    let num = head
        .iter()
        .position(|h| is(h, NUMBER) || num.as_deref() == Some(h.trim().to_lowercase().as_str()))
        .context("invalid: the CSV has no Record number (レコード番号) column; add it when exporting, so records are known again")?;
    // The first column marks where a record starts, in an app with tables.
    let starts = num != 0
        && rows
            .iter()
            .all(|r| matches!(r.first().map(|c| c.trim()), Some("*" | "") | None))
        && rows.first().is_some_and(|r| r[0].trim() == "*");
    let mut records: Vec<Vec<Vec<String>>> = vec![];
    let mut unnumbered = 0;
    for r in rows {
        let more = if starts { r[0].trim() != "*" } else { false };
        if let (true, Some(last)) = (more, records.last_mut()) {
            last.push(r);
        } else if r.get(num).is_some_and(|v| number(v).is_some()) {
            records.push(vec![r]);
        } else {
            unnumbered += 1;
        }
    }
    let all: Vec<Vec<String>> = records.iter().flatten().cloned().collect();

    // Columns that differ between the rows of one record are in a table.
    let mut inner = vec![false; head.len()];
    for rec in records.iter().filter(|r| r.len() > 1) {
        for (i, x) in inner.iter_mut().enumerate() {
            *x |= rec.iter().any(|r| r.get(i) != rec[0].get(i));
        }
    }
    inner[0] &= !starts;
    let mut fields: Vec<Field> = vec![];
    let mut columns: Vec<Column> = vec![];
    let mut table = Field {
        code: "table".into(),
        label: "Table".into(),
        ty: "SUBTABLE".into(),
        ..Field::default()
    };
    for (at, h) in head.iter().enumerate() {
        if starts && at == 0 {
            continue;
        }
        let opt = option_of(h, &all, at);
        let label = opt.map_or(h.as_str(), |o| o.0).trim().to_string();
        let to = if inner[at] {
            &mut table.fields
        } else {
            &mut fields
        };
        if let (Some((_, o)), Some(f)) = (
            opt,
            to.iter_mut()
                .find(|f| f.label == label && f.ty == "CHECK_BOX"),
        ) {
            f.options.push(o.to_string());
            columns.push(Column {
                at,
                code: f.code.clone(),
                option: Some(o.to_string()),
            });
            continue;
        }
        let like = known.and_then(|k| {
            let list = if inner[at] {
                k.fields.iter().flat_map(|f| &f.fields).collect::<Vec<_>>()
            } else {
                k.fields.iter().collect()
            };
            list.into_iter().find(|f| f.label == label)
        });
        let mut f = match like {
            Some(f) => f.clone(),
            None => {
                let vals: Vec<&str> = all
                    .iter()
                    .filter_map(|r| r.get(at))
                    .map(|v| v.trim())
                    .filter(|v| !v.is_empty())
                    .collect();
                Field {
                    code: label.clone(),
                    ty: if opt.is_some() {
                        "CHECK_BOX".into()
                    } else {
                        guess(&label, &vals, inner[at])
                    },
                    label: label.clone(),
                    options: opt.map(|o| o.1.to_string()).into_iter().collect(),
                    ..Field::default()
                }
            }
        };
        if f.code.is_empty() {
            f.code = format!("column {}", at + 1);
            f.label = f.code.clone();
        }
        // Two fields of one name: keep both.
        while to.iter().any(|x| x.code == f.code) {
            f.code.push('+');
        }
        columns.push(Column {
            at,
            code: f.code.clone(),
            option: opt.map(|o| o.1.to_string()),
        });
        to.push(f);
    }
    if !table.fields.is_empty() {
        fields.push(table.clone());
    }
    let of = |ty: &str| fields.iter().find(|f| f.ty == ty).map(|f| f.code.clone());
    // Without its process, an app's statuses are the ones seen.
    let (mut states, mut actions) = (vec![], vec![]);
    if let Some(k) = known.filter(|k| !k.states.is_empty()) {
        states = k.states.clone();
        actions = k.actions.clone();
    }
    if let Some(at) = of("STATUS").and_then(|c| columns.iter().find(|x| x.code == c)) {
        for v in all.iter().filter_map(|r| r.get(at.at)).map(|v| v.trim()) {
            if !v.is_empty() && !states.iter().any(|s: &State| s.name == v) {
                states.push(State {
                    name: v.to_string(),
                    ..State::default()
                });
            }
        }
    }
    let form = Form {
        name: known.map_or_else(|| format!("Kintone app {}", place.app), |k| k.name.clone()),
        fields: fields.clone(),
        states,
        actions,
    };
    let r = reader(place, form)?;
    let mut out = Builder::new(&r, limit);
    out.b
        .warnings
        .retain(|w| !w.starts_with("Process management"));
    let mut at: HashMap<u64, usize> = HashMap::new();
    let mut twice = 0;
    for rec in &records {
        let Some(id) = rec[0].get(num).and_then(|v| number(v)) else {
            continue;
        };
        if at.contains_key(&id) {
            twice += 1;
            continue;
        }
        let mut v = values(&columns, &fields, &rec[0], &r.place);
        if !table.fields.is_empty() {
            let list: Vec<Value> = rec
                .iter()
                .map(|row| values(&columns, &table.fields, row, &r.place))
                .filter(|row| {
                    row.values().any(|v| {
                        !matches!(&v["value"], Value::String(s) if s.is_empty())
                            && v["value"] != json!([])
                    })
                })
                .map(|row| json!({"value": row}))
                .collect();
            v.insert(table.code.clone(), json!({"value": list}));
        }
        v.insert("$id".into(), json!({"value": id.to_string()}));
        at.insert(id, out.b.items.len());
        let mut it = r.item(&Value::Object(v), true);
        // A file's revision is nobody's: don't write back against it.
        it.rev = None;
        out.add(it);
    }
    let lost = comments(&mut out, &talk, &at, &r.place);
    if talk.is_empty() {
        out.b.warnings.push("The CSV has no comments; Kintone exports them as a file of their own. Put both in one ZIP to bring them.".into());
    }
    if lost > 0 {
        out.b.warnings.push(format!(
            "{lost} comments are on records that aren't in the CSV and were left out."
        ));
    }
    if unnumbered + twice > 0 {
        out.b.warnings.push(format!(
            "{unnumbered} rows without a record number and {twice} with one that came before were left out."
        ));
    }
    if known.is_none() {
        out.b.warnings.push("A CSV doesn't say what type its fields are, so types are guessed from names and values. Attachments and related records aren't in it. Importing with an API token brings both the types and the attachments.".into());
    }
    if !table.fields.is_empty() && known.is_none() {
        out.b.warnings.push("The CSV doesn't say which columns are in which table, so they are shown as one; a column that never changes within a record is shown as a field.".into());
    }
    Ok(out.finish())
}

/// A field's type, from its name and what's in it.
fn guess(label: &str, vals: &[&str], inner: bool) -> String {
    if !inner {
        if let Some((ty, _)) = SYSTEM.iter().find(|(_, names)| is(label, names)) {
            return ty.to_string();
        }
    }
    let l = label.to_lowercase();
    let all = |f: &dyn Fn(&str) -> bool| !vals.is_empty() && vals.iter().all(|v| f(v));
    let date = |v: &str| v.len() <= 10 && v.contains(['-', '/']) && day_of(v).is_some();
    if ["担当", "責任者", "assignee", "owner", "person in charge"]
        .iter()
        .any(|w| l.contains(w))
        && vals.iter().all(|v| v.len() <= 200)
    {
        "USER_SELECT"
    } else if all(&date) {
        "DATE"
    } else if all(&|v| v.len() > 10 && v.contains(':') && time_of(&v.replace('/', "-")) != 0) {
        "DATETIME"
    } else if all(&|v| {
        // `007` and phone numbers are text.
        v.parse::<f64>().is_ok() && (!v.starts_with('0') || v == "0" || v.starts_with("0."))
    }) {
        "NUMBER"
    } else if vals.iter().any(|v| v.contains('\n') || v.len() > 300) {
        "MULTI_LINE_TEXT"
    } else {
        "SINGLE_LINE_TEXT"
    }
    .into()
}

/// A time in the file, which is in the hours of who exported it: taken as
/// the service's own (Japan's for cybozu.com).
fn time(v: &str, place: &Place) -> String {
    let t = v.trim().replace('/', "-");
    let ms = match time_of(&t) {
        0 => time_of(v.trim()),
        ms => ms,
    };
    if ms == 0 {
        return String::new();
    }
    let zoned = t.ends_with('Z') || t.contains('+');
    iso_of(if zoned {
        ms
    } else {
        ms - place.zone().0 * 3_600_000
    })
}

/// A row's cells as the API's values.
fn values(
    columns: &[Column],
    fields: &[Field],
    row: &[String],
    place: &Place,
) -> Map<String, Value> {
    let mut many: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut out = Map::new();
    for c in columns {
        let Some(f) = fields.iter().find(|f| f.code == c.code) else {
            continue;
        };
        let v = row.get(c.at).map(|v| v.trim()).unwrap_or("");
        if let Some(o) = &c.option {
            let l = many.entry(&f.code).or_default();
            if v == "1" {
                l.push(o.clone());
            }
            continue;
        }
        let lines = || v.lines().map(str::trim).filter(|l| !l.is_empty());
        let x = match f.ty.as_str() {
            "USER_SELECT" | "ORGANIZATION_SELECT" | "GROUP_SELECT" | "STATUS_ASSIGNEE" => {
                lines().map(|l| json!({"code": l, "name": l})).collect()
            }
            "CREATOR" | "MODIFIER" => json!({"code": v, "name": v}),
            "CATEGORY" | "CHECK_BOX" | "MULTI_SELECT" => lines().collect(),
            "FILE" => lines().map(|l| json!({"name": l})).collect(),
            "DATE" => json!(day_of(v).unwrap_or_else(|| v.to_string())),
            "DATETIME" | "CREATED_TIME" | "UPDATED_TIME" => json!(time(v, place)),
            _ => json!(v),
        };
        out.insert(f.code.clone(), json!({"value": x}));
    }
    for (code, l) in many {
        out.insert(code.to_string(), json!({"value": l}));
    }
    out
}

/// The comments' own file. Answers how many had no record.
fn comments(
    out: &mut Builder,
    rows: &[Vec<String>],
    at: &HashMap<u64, usize>,
    place: &Place,
) -> usize {
    let Some(head) = rows.first() else { return 0 };
    let col = |names: &[&str]| head.iter().position(|h| is(h, names));
    let (rec, num) = (col(NUMBER), col(COMMENT_NUMBER));
    let who = col(&["posted by", "created by", "投稿者", "作成者"]);
    let when = col(&[
        "posted datetime",
        "created datetime",
        "投稿日時",
        "作成日時",
    ]);
    let text = col(&["comment", "コメント"]);
    let mut lost = 0;
    for r in &rows[1..] {
        let cell = |c: Option<usize>| c.and_then(|c| r.get(c)).map(|v| v.trim()).unwrap_or("");
        let found = number(cell(rec)).and_then(|id| Some((id, *at.get(&id)?)));
        let (Some((id, i)), Ok(n)) = (found, cell(num).parse::<u64>()) else {
            lost += 1;
            continue;
        };
        let name = match cell(who) {
            "" => "Someone",
            w => w,
        };
        out.b.items[i].comments_read = true;
        out.comment(
            i,
            Comment {
                id: format!("{}#{n}", place.item(id)),
                author: name.to_string(),
                body: super::discord::quiet(cell(text)),
                login: name.to_string(),
                created: crate::tongs::ms_of(&time(cell(when), place)),
            },
        );
    }
    lost
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = "レコードの開始行,レコード番号,件名,担当者,期限,ステータス,金額,種別[新規],種別[更新],作成者,作成日時,品名,数量,備考\n\
*,7,見積もり①,tanaka,2026/12/25,処理中,120000,1,,suzuki,2026/12/01 09:30,椅子,4,\"一行目\n二行目\"\n\
,7,見積もり①,tanaka,2026/12/25,処理中,120000,1,,suzuki,2026/12/01 09:30,机|大,2,\"一行目\n二行目\"\n\
*,9,〜髙島様,\"tanaka\nsuzuki\",,完了,0,,1,suzuki,2026/12/02 10:00,,,\n";
    const TALK: &str = "レコード番号,コメント番号,投稿者,投稿日時,コメント\n\
7,1,suzuki,2026/12/01 10:00,確認しました @aiko\n\
99,1,suzuki,2026/12/01 10:00,別の\n";

    fn bundle(files: Vec<Vec<u8>>) -> Bundle {
        let place = Place::parse("example.cybozu.com", "12").unwrap();
        read(files, place, None, 4 << 20, |p, f| {
            let m = f.suggest();
            Ok(Reader::new(p, f, m, &HashMap::new()))
        })
        .unwrap()
    }

    #[test]
    fn japanese_app_with_a_table_and_comments() {
        let b = bundle(vec![APP.into(), TALK.into()]);
        assert_eq!(b.items.len(), 2);
        let it = &b.items[0];
        assert_eq!(it.id, "example.cybozu.com:12:7");
        assert_eq!(it.title, "見積もり①");
        assert_eq!(it.url, "https://example.cybozu.com/k/12/show#record=7");
        let t = it.task.as_ref().unwrap();
        assert_eq!(
            (t.status.as_str(), t.due.as_deref()),
            ("処理中", Some("2026-12-25"))
        );
        assert_eq!(b.name_of(&t.assignees[0]), "tanaka");
        assert_eq!(it.pm.as_ref().unwrap().category, "doing");
        assert!(
            it.body
                .contains("| 品名 | 数量 |\n| --- | --- |\n| 椅子 | 4 |\n| 机\\|大 | 2 |"),
            "{}",
            it.body
        );
        assert!(it.body.starts_with("一行目\n二行目"), "{}", it.body);
        assert!(it.body.contains("| 種別 | 新規 |"), "{}", it.body);
        // 9:30 in Japan.
        assert_eq!(iso_of(it.created), "2026-12-01T00:30:00.000Z");
        assert_eq!(it.comments[0].id, "example.cybozu.com:12:7#1");
        assert_eq!(it.comments[0].body, "確認しました @\u{2060}aiko");
        assert!(
            b.warnings.iter().any(|w| w.starts_with("1 comments")),
            "{:?}",
            b.warnings
        );
        let two = &b.items[1];
        assert_eq!(two.task.as_ref().unwrap().assignees.len(), 2);
        assert_eq!(two.pm.as_ref().unwrap().category, "done");
        assert!(!two.body.contains("品名"), "an empty table: {}", two.body);
    }

    #[test]
    fn shift_jis_reads_the_same() {
        let (sjis, _, bad) = encoding_rs::SHIFT_JIS.encode(APP);
        assert!(!bad && std::str::from_utf8(&sjis).is_err());
        let (a, b) = (bundle(vec![sjis.into_owned()]), bundle(vec![APP.into()]));
        assert_eq!(a.items, b.items);
        let bom = [b"\xef\xbb\xbf".as_slice(), APP.as_bytes()].concat();
        assert_eq!(bundle(vec![bom]).items, b.items);
        assert!(text_of(&[0x82, 0xff, 0xfd, 0xfe]).is_err());
    }

    #[test]
    fn needs_record_numbers_and_one_app() {
        let place = Place::parse("example.cybozu.com", "12").unwrap();
        let r = |p, f: Form| {
            let m = f.suggest();
            Ok(Reader::new(p, f, m, &HashMap::new()))
        };
        let e = read(vec!["件名\nあ\n".into()], place.clone(), None, 1, r).unwrap_err();
        assert!(e.to_string().contains("レコード番号"), "{e}");
        let e = read(vec![APP.into(), APP.into()], place, None, 1, r).unwrap_err();
        assert!(e.to_string().contains("one at a time"), "{e}");
    }
}
