// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! CSV as the tools export it (RFC 4180: quoted fields, doubled quotes,
//! line breaks inside quotes), and a table that finds columns by header
//! name, case and spacing aside, keeping repeated columns (Jira writes one
//! `Comment` column per comment).

use anyhow::{ensure, Result};

/// Cells in one field, at most.
const MAX_CELL: usize = 1 << 20;

/// Parses CSV text into rows. A BOM is dropped; `;` or tab is used when
/// the header has no comma but has those.
pub fn parse(text: &str) -> Result<Vec<Vec<String>>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let first = text.lines().next().unwrap_or("");
    let sep = if first.contains(',') {
        ','
    } else if first.contains('\t') {
        '\t'
    } else if first.contains(';') {
        ';'
    } else {
        ','
    };
    let mut rows = vec![];
    let mut row: Vec<String> = vec![];
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cell.push('"');
                } else {
                    quoted = false;
                }
            } else {
                cell.push(c);
            }
        } else if c == '"' && cell.is_empty() {
            quoted = true;
        } else if c == sep {
            row.push(std::mem::take(&mut cell));
        } else if c == '\n' || c == '\r' {
            if c == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            row.push(std::mem::take(&mut cell));
            if !(row.len() == 1 && row[0].is_empty()) {
                rows.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
        } else {
            cell.push(c);
        }
        ensure!(cell.len() <= MAX_CELL, "too big: a CSV cell is over 1 MiB");
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    Ok(rows)
}

fn norm(h: &str) -> String {
    h.trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Rows under a header.
pub struct Table {
    pub header: Vec<String>,
    norm: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    pub fn new(mut rows: Vec<Vec<String>>) -> Table {
        let header = if rows.is_empty() {
            vec![]
        } else {
            rows.remove(0)
        };
        Table {
            norm: header.iter().map(|h| norm(h)).collect(),
            header,
            rows,
        }
    }

    /// Whether any of these headers is present.
    pub fn has(&self, names: &[&str]) -> bool {
        names.iter().any(|n| self.norm.contains(&norm(n)))
    }

    /// The first non-empty value under any of `names`, tried in order.
    pub fn get<'a>(&self, row: &'a [String], names: &[&str]) -> Option<&'a str> {
        for n in names {
            let n = norm(n);
            for (i, h) in self.norm.iter().enumerate() {
                if *h == n {
                    if let Some(v) = row.get(i).map(|v| v.trim()).filter(|v| !v.is_empty()) {
                        return Some(v);
                    }
                }
            }
        }
        None
    }

    /// Every non-empty value in columns called `name`.
    pub fn all<'a>(&self, row: &'a [String], name: &str) -> Vec<&'a str> {
        let n = norm(name);
        self.norm
            .iter()
            .enumerate()
            .filter(|(_, h)| **h == n)
            .filter_map(|(i, _)| row.get(i).map(|v| v.trim()).filter(|v| !v.is_empty()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_breaks_and_repeats() {
        let t = "\u{feff}Summary,Comment,Comment\r\n\"Fix \"\"it\"\"\",\"a\nb\",c\n\nx,,\n";
        let rows = parse(t).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1], vec!["Fix \"it\"", "a\nb", "c"]);
        let tb = Table::new(rows);
        assert_eq!(tb.get(&tb.rows[0], &["summary"]), Some("Fix \"it\""));
        assert_eq!(tb.all(&tb.rows[0], "comment"), vec!["a\nb", "c"]);
        assert!(tb.all(&tb.rows[1], "comment").is_empty());
        assert_eq!(parse("a;b\n1;2").unwrap()[1], vec!["1", "2"]);
    }
}
