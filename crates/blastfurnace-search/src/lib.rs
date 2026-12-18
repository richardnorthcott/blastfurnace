// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Search over everything in Blastfurnace: posts, comments, code, tasks, agent
//! runs, the Library, memory and the calendar.
//!
//! The same engine as Butter's mail search: Tantivy with a tokenizer for any
//! language (CJK as bigrams, NFKC-normalized), exact, prefix and
//! typo-tolerant matching, and an index encrypted on disk in the BIX1 format
//! (see [`crypt_dir`]). The index holds only what the encrypted library
//! already has, so it can always be rebuilt.
//!
//! Query language: free words (all must match; the last is a prefix as you
//! type), "quoted phrases", `-word` and `-"phrase"` (must not match),
//! `kind:post|comment|code|task|run|list|library|memory|event` (or `is:`
//! with a kind), `from:handle`, `in:space-id`, `before:2026-12-01`,
//! `after:2026-11-01`, `on:2026-11-05` (that day), `during:2026-11` or
//! `during:2026` (that month or year), and `any:` at the start to rank by
//! how many words match instead of needing all (question mode, for
//! "meaning" search where an AI or the caller adds synonyms and
//! translations).
//!
//! Filters the index can't answer by itself are split off by
//! [`split_filters`] for the caller, who knows the rest of the replica:
//! `has:file|link|image|poll|task|pin`, `is:unread|saved|pinned|thread|mine`,
//! `mentions:@handle` and `in:#space-name` / `in:@handle` (a direct
//! message). See docs/protocol/chat.md, "Search", for the whole grammar.

pub mod crypt_dir;
pub mod tokenizer;

use anyhow::Result;
use serde::Serialize;
use std::path::Path;
use std::sync::Mutex;
use tantivy::collector::{Count, TopDocs};
use tantivy::directory::MmapDirectory;
use tantivy::query::{
    AllQuery, BooleanQuery, BoostQuery, FuzzyTermQuery, Occur, PhraseQuery, Query, RangeQuery,
    TermQuery,
};
use tantivy::schema::{
    Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions, Value, FAST, INDEXED, STORED,
    STRING,
};
use tantivy::{
    doc, DocId, Index, IndexReader, IndexWriter, ReloadPolicy, Score, SegmentReader,
    TantivyDocument, Term,
};
use tokenizer::{query_tokens, QueryToken, TextTokenizer};

/// One thing to find.
#[derive(Debug, Clone, Default)]
pub struct Doc {
    /// Unique: "post:p_…", "comment:c_…", "library:Specs/x.md".
    pub key: String,
    /// post, comment, task, run, library, memory, event.
    pub kind: String,
    pub space: String,
    /// The post it belongs to, if any (so a whole thread can be replaced).
    pub post: String,
    pub title: String,
    pub body: String,
    /// Fenced code found in the body, searchable on its own.
    pub code: String,
    /// "@handle Name".
    pub author: String,
    /// Milliseconds since 1970.
    pub at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub key: String,
    pub kind: String,
    pub space: String,
    pub post: String,
    pub score: f32,
}

#[derive(Clone, Copy)]
struct Fields {
    key: Field,
    kind: Field,
    space: Field,
    post: Field,
    title: Field,
    body: Field,
    code: Field,
    author: Field,
    at: Field,
}

fn schema() -> (Schema, Fields) {
    let mut b = Schema::builder();
    let text = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(tokenizer::NAME)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    );
    let f = Fields {
        key: b.add_text_field("key", STRING | STORED),
        kind: b.add_text_field("kind", STRING | STORED),
        space: b.add_text_field("space", STRING | STORED),
        post: b.add_text_field("post", STRING | STORED),
        title: b.add_text_field("title", text.clone()),
        body: b.add_text_field("body", text.clone()),
        code: b.add_text_field("code", text.clone()),
        author: b.add_text_field("author", text),
        at: b.add_i64_field("at", INDEXED | FAST),
    };
    (b.build(), f)
}

const INDEX_VERSION: &str = "1";
const VERSION_FILE: &str = "blastfurnace-index-version";
const KEY_MARKER: &str = "blastfurnace-index-key";
const KEY_CHECK: &[u8] = b"blastfurnace-index-key-ok";

pub struct SearchIndex {
    #[allow(dead_code)]
    index: Index,
    reader: IndexReader,
    writer: Mutex<IndexWriter>,
    f: Fields,
    needs_rebuild: bool,
}

impl SearchIndex {
    /// Opens (or creates) the index in `dir`, sealed with `key`. An index
    /// sealed with another key, or from an older version, is cleared and
    /// marked for a rebuild.
    pub fn open(dir: &Path, key: &[u8; 32]) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let marker = dir.join(KEY_MARKER);
        let ok = std::fs::read_to_string(dir.join(VERSION_FILE))
            .unwrap_or_default()
            .trim()
            == INDEX_VERSION
            && std::fs::read(&marker)
                .ok()
                .and_then(|d| crypt_dir::open(key, Path::new(KEY_MARKER), &d).ok())
                .is_some_and(|p| p == KEY_CHECK);
        let mut needs_rebuild = false;
        if !ok {
            for e in std::fs::read_dir(dir)? {
                let p = e?.path();
                if p.is_dir() {
                    std::fs::remove_dir_all(&p)?
                } else {
                    std::fs::remove_file(&p)?
                }
            }
            std::fs::write(dir.join(VERSION_FILE), INDEX_VERSION)?;
            std::fs::write(
                &marker,
                crypt_dir::seal(key, Path::new(KEY_MARKER), KEY_CHECK),
            )?;
            needs_rebuild = true;
        }
        let (schema, f) = schema();
        let index = Index::open_or_create(crypt_dir::EncryptedDirectory::open(dir, key)?, schema)?;
        let mut s = Self::from_index(index, f)?;
        s.needs_rebuild = needs_rebuild;
        Ok(s)
    }

    /// A plain index in a folder (for tests).
    pub fn open_plain(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let (schema, f) = schema();
        Self::from_index(Index::open_or_create(MmapDirectory::open(dir)?, schema)?, f)
    }

    pub fn in_memory() -> Result<Self> {
        let (schema, f) = schema();
        let mut s = Self::from_index(Index::create_in_ram(schema), f)?;
        s.needs_rebuild = true;
        Ok(s)
    }

    fn from_index(index: Index, f: Fields) -> Result<Self> {
        index.tokenizers().register(tokenizer::NAME, TextTokenizer);
        // Small: the Air has little memory to spare.
        let writer = index.writer_with_num_threads(1, 32 * 1024 * 1024)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Self {
            index,
            reader,
            writer: Mutex::new(writer),
            f,
            needs_rebuild: false,
        })
    }

    /// True when the index was (re)created and must be filled from the store.
    pub fn needs_rebuild(&self) -> bool {
        self.needs_rebuild
    }

    fn writer(&self) -> Result<std::sync::MutexGuard<'_, IndexWriter>> {
        self.writer
            .lock()
            .map_err(|_| anyhow::anyhow!("index lock poisoned"))
    }

    /// Adds or replaces one document.
    pub fn put(&self, d: &Doc) -> Result<()> {
        let w = self.writer()?;
        w.delete_term(Term::from_field_text(self.f.key, &d.key));
        let f = self.f;
        let mut doc = doc!(
            f.key => d.key.clone(), f.kind => d.kind.clone(), f.space => d.space.clone(), f.post => d.post.clone(),
            f.title => d.title.clone(), f.body => d.body.clone(), f.code => d.code.clone(),
            f.author => d.author.clone(), f.at => d.at,
        );
        if !d.code.trim().is_empty() {
            // Found by kind:code as well as its own kind.
            doc.add_text(f.kind, "code");
        }
        w.add_document(doc)?;
        Ok(())
    }

    pub fn delete(&self, key: &str) -> Result<()> {
        self.writer()?
            .delete_term(Term::from_field_text(self.f.key, key));
        Ok(())
    }

    /// Removes a post and everything filed under it.
    pub fn delete_post(&self, post: &str) -> Result<()> {
        self.writer()?
            .delete_term(Term::from_field_text(self.f.post, post));
        Ok(())
    }

    /// Removes every document of a kind (before refilling it).
    pub fn delete_kind(&self, kind: &str) -> Result<()> {
        self.writer()?
            .delete_term(Term::from_field_text(self.f.kind, kind));
        Ok(())
    }

    pub fn clear(&self) -> Result<()> {
        self.writer()?.delete_all_documents()?;
        Ok(())
    }

    pub fn commit(&self) -> Result<()> {
        self.writer()?.commit()?;
        self.reader.reload()?;
        Ok(())
    }

    pub fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    fn words(&self, word: &str, fields: &[(Field, f32)], prefix: bool) -> Box<dyn Query> {
        let len = word.chars().count();
        let distance: u8 = if len >= 8 {
            2
        } else if len >= 4 {
            1
        } else {
            0
        };
        let mut should: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for &(field, boost) in fields {
            let term = Term::from_field_text(field, word);
            should.push((
                Occur::Should,
                Box::new(BoostQuery::new(
                    Box::new(TermQuery::new(term.clone(), IndexRecordOption::WithFreqs)),
                    boost * 2.0,
                )),
            ));
            if prefix && len >= 2 {
                should.push((
                    Occur::Should,
                    Box::new(BoostQuery::new(
                        Box::new(FuzzyTermQuery::new_prefix(term.clone(), 0, true)),
                        boost * 0.8,
                    )),
                ));
            }
            if distance > 0 {
                should.push((
                    Occur::Should,
                    Box::new(BoostQuery::new(
                        Box::new(FuzzyTermQuery::new(term, distance, true)),
                        boost * 0.5,
                    )),
                ));
            }
        }
        Box::new(BooleanQuery::new(should))
    }

    fn cjk(&self, tok: &QueryToken, fields: &[(Field, f32)]) -> Box<dyn Query> {
        let mut should: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for &(field, boost) in fields {
            let q: Box<dyn Query> = match tok {
                QueryToken::Cjk(g) if g.len() > 1 => Box::new(PhraseQuery::new(
                    g.iter().map(|x| Term::from_field_text(field, x)).collect(),
                )),
                QueryToken::Cjk(g) => Box::new(TermQuery::new(
                    Term::from_field_text(field, &g[0]),
                    IndexRecordOption::WithFreqs,
                )),
                QueryToken::CjkChar(c) => Box::new(FuzzyTermQuery::new_prefix(
                    Term::from_field_text(field, c),
                    0,
                    false,
                )),
                QueryToken::Word(w) => Box::new(TermQuery::new(
                    Term::from_field_text(field, w),
                    IndexRecordOption::WithFreqs,
                )),
            };
            should.push((Occur::Should, Box::new(BoostQuery::new(q, boost))));
        }
        Box::new(BooleanQuery::new(should))
    }

    fn phrase(&self, s: &str, fields: &[(Field, f32)]) -> Box<dyn Query> {
        if s.chars().any(tokenizer::is_cjk) {
            let parts: Vec<(Occur, Box<dyn Query>)> = query_tokens(s)
                .iter()
                .map(|t| (Occur::Must, self.cjk(t, fields)))
                .collect();
            return Box::new(BooleanQuery::new(parts));
        }
        let words: Vec<String> = tokenizer::tokenize(s).into_iter().map(|t| t.text).collect();
        let mut any: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for &(field, boost) in fields {
            let terms: Vec<Term> = words
                .iter()
                .map(|w| Term::from_field_text(field, w))
                .collect();
            let q: Box<dyn Query> = match terms.len() {
                0 => continue,
                1 => Box::new(TermQuery::new(
                    terms[0].clone(),
                    IndexRecordOption::WithFreqs,
                )),
                _ => Box::new(PhraseQuery::new(terms)),
            };
            any.push((Occur::Should, Box::new(BoostQuery::new(q, boost))));
        }
        Box::new(BooleanQuery::new(any))
    }

    /// Searches with the query language above. Spaces outside `spaces` (when
    /// given) are never returned.
    pub fn search(
        &self,
        query: &str,
        spaces: Option<&[String]>,
        limit: usize,
    ) -> Result<(Vec<Hit>, usize)> {
        let q = parse(query);
        let f = self.f;
        let all = [
            (f.title, 3.0),
            (f.body, 1.0),
            (f.code, 1.2),
            (f.author, 1.5),
        ];
        let mut text: Vec<Box<dyn Query>> = Vec::new();
        let n = q.terms.len();
        for (i, (t, quoted)) in q.terms.iter().enumerate() {
            if *quoted {
                text.push(self.phrase(t, &all));
                continue;
            }
            let toks = query_tokens(t);
            for (j, tok) in toks.iter().enumerate() {
                text.push(match tok {
                    QueryToken::Word(w) => {
                        self.words(w, &all, q.open && i + 1 == n && j + 1 == toks.len())
                    }
                    c => self.cjk(c, &all),
                });
            }
        }
        let mut must: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        // Phrases to leave out are found on their own and dropped after:
        // a phrase query can't be a MustNot clause (its scorer can't be
        // asked to go back).
        let mut excluded: Vec<Box<dyn Query>> = vec![];
        for (t, quoted) in &q.not {
            let x: Box<dyn Query> = if *quoted || t.chars().any(tokenizer::is_cjk) {
                excluded.push(self.phrase(t, &all));
                continue;
            } else {
                let toks: Vec<(Occur, Box<dyn Query>)> = query_tokens(t)
                    .iter()
                    .map(|tok| {
                        let q: Box<dyn Query> = match tok {
                            QueryToken::Word(w) => {
                                let mut any: Vec<(Occur, Box<dyn Query>)> = Vec::new();
                                for &(field, _) in &all {
                                    any.push((
                                        Occur::Should,
                                        Box::new(TermQuery::new(
                                            Term::from_field_text(field, w),
                                            IndexRecordOption::Basic,
                                        )),
                                    ));
                                }
                                Box::new(BooleanQuery::new(any))
                            }
                            c => self.cjk(c, &all),
                        };
                        (Occur::Must, q)
                    })
                    .collect();
                Box::new(BooleanQuery::new(toks))
            };
            must.push((Occur::MustNot, x));
        }
        if q.any && !text.is_empty() {
            must.push((
                Occur::Must,
                Box::new(BooleanQuery::new(
                    text.into_iter().map(|x| (Occur::Should, x)).collect(),
                )),
            ));
        } else {
            must.extend(text.into_iter().map(|x| (Occur::Must, x)));
        }
        for who in &q.from {
            let toks = query_tokens(who);
            for tok in &toks {
                if let QueryToken::Word(w) = tok {
                    must.push((Occur::Must, self.words(w, &[(f.author, 1.0)], true)));
                }
            }
        }
        let exact = |field: Field, v: &str| -> Box<dyn Query> {
            Box::new(TermQuery::new(
                Term::from_field_text(field, v),
                IndexRecordOption::Basic,
            ))
        };
        if !q.kinds.is_empty() {
            let mut any: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            for k in &q.kinds {
                any.push((Occur::Should, exact(f.kind, k)));
            }
            must.push((Occur::Must, Box::new(BooleanQuery::new(any))));
        }
        if let Some(sp) = &q.space {
            must.push((Occur::Must, exact(f.space, sp)));
        }
        if let Some(allowed) = spaces {
            let any: Vec<(Occur, Box<dyn Query>)> = allowed
                .iter()
                .map(|s| (Occur::Should, exact(f.space, s)))
                .collect();
            must.push((Occur::Must, Box::new(BooleanQuery::new(any))));
        }
        if q.after.is_some() || q.before.is_some() {
            use std::ops::Bound;
            let lo = q.after.map_or(Bound::Unbounded, |a| {
                Bound::Included(Term::from_field_i64(f.at, a))
            });
            let hi = q.before.map_or(Bound::Unbounded, |b| {
                Bound::Excluded(Term::from_field_i64(f.at, b))
            });
            must.push((Occur::Must, Box::new(RangeQuery::new(lo, hi))));
        }
        must.push((Occur::Should, Box::new(AllQuery)));
        let query = BooleanQuery::new(must);
        let searcher = self.reader.searcher();
        let now = now_ms();
        let mut drop: std::collections::HashSet<tantivy::DocAddress> = Default::default();
        for x in &excluded {
            drop.extend(searcher.search(x.as_ref(), &tantivy::collector::DocSetCollector)?);
        }
        let has_text = !q.terms.is_empty();
        let collector = TopDocs::with_limit(limit.max(1) + drop.len()).tweak_score(
            move |seg: &SegmentReader| {
                let at = seg.fast_fields().i64("at").unwrap().first_or_default_col(0);
                move |doc: DocId, score: Score| {
                    let age_days = ((now - at.get_val(doc)).max(0) as f32) / 86_400_000.0;
                    if has_text {
                        score * (1.0 + 0.4 * (-age_days / 180.0).exp())
                    } else {
                        at.get_val(doc) as f32
                    }
                }
            },
        );
        let (top, total) = searcher.search(&query, &(collector, Count))?;
        let total = if drop.is_empty() {
            total
        } else {
            total.saturating_sub(
                searcher
                    .search(&query, &tantivy::collector::DocSetCollector)?
                    .intersection(&drop)
                    .count(),
            )
        };
        let top: Vec<_> = top
            .into_iter()
            .filter(|(_, a)| !drop.contains(a))
            .take(limit.max(1))
            .collect();
        let mut hits = Vec::new();
        for (score, addr) in top {
            let d: TantivyDocument = searcher.doc(addr)?;
            let s = |field: Field| {
                d.get_first(field)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            hits.push(Hit {
                key: s(f.key),
                kind: s(f.kind),
                space: s(f.space),
                post: s(f.post),
                score,
            });
        }
        Ok((hits, total))
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[derive(Debug, Default, PartialEq)]
struct Parsed {
    terms: Vec<(String, bool)>,
    /// Words and phrases that must not match (`-word`, `-"a phrase"`).
    not: Vec<(String, bool)>,
    open: bool,
    any: bool,
    kinds: Vec<String>,
    from: Vec<String>,
    space: Option<String>,
    before: Option<i64>,
    after: Option<i64>,
}

fn day_ms(s: &str) -> Option<i64> {
    let mut it = s.split('-');
    let (y, m, d): (i64, u32, u32) = (
        it.next()?.parse().ok()?,
        it.next()?.parse().ok()?,
        it.next()?.parse().ok()?,
    );
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // days_from_civil
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2.rem_euclid(400);
    let mm = i64::from(m);
    let doy = (153 * (if mm > 2 { mm - 3 } else { mm + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400_000)
}

/// The first day of a month or year (`2026-11`, `2026`) and the day after
/// its end, as ms.
fn span_ms(s: &str) -> Option<(i64, i64)> {
    if let Some(d) = day_ms(s) {
        return Some((d, d + 86_400_000));
    }
    let mut it = s.split('-');
    let y: i64 = it.next()?.parse().ok()?;
    if !(1970..=9999).contains(&y) {
        return None;
    }
    match it.next() {
        None => Some((
            day_ms(&format!("{y}-01-01"))?,
            day_ms(&format!("{}-01-01", y + 1))?,
        )),
        Some(m) => {
            let m: u32 = m.parse().ok()?;
            if it.next().is_some() || !(1..=12).contains(&m) {
                return None;
            }
            let next = if m == 12 {
                format!("{}-01-01", y + 1)
            } else {
                format!("{y}-{:02}-01", m + 1)
            };
            Some((day_ms(&format!("{y}-{m:02}-01"))?, day_ms(&next)?))
        }
    }
}

/// Kinds of document in the index; `is:` with one of these is `kind:`.
pub const KINDS: &[&str] = &[
    "post", "comment", "code", "task", "run", "list", "library", "memory", "event",
];

/// Filters for the caller to apply (see the module's notes).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Filters {
    /// `has:` values: file, link, image, poll, task, pin.
    pub has: Vec<String>,
    /// `is:` values other than kinds: unread, saved, pinned, thread, mine.
    pub is: Vec<String>,
    /// `mentions:` handles, without the `@` (`me` is left as it is).
    pub mentions: Vec<String>,
    /// `in:#name`: spaces by name, without the `#`.
    pub in_names: Vec<String>,
    /// `in:@handle`: direct messages with these people.
    pub in_dms: Vec<String>,
}

impl Filters {
    pub fn is_empty(&self) -> bool {
        *self == Filters::default()
    }
}

pub const HAS: &[&str] = &["file", "link", "image", "poll", "task", "pin"];
pub const IS: &[&str] = &["unread", "saved", "pinned", "thread", "mine"];

/// Splits the filters the index can't answer out of a query: answers the
/// query for [`SearchIndex::search`] and the filters. Unknown `has:` and
/// `is:` values stay in the query as words.
pub fn split_filters(input: &str) -> (String, Filters) {
    let mut f = Filters::default();
    let mut rest: Vec<String> = vec![];
    let mut cur = String::new();
    let mut chars = input.chars().peekable();
    let take = |w: String, f: &mut Filters, rest: &mut Vec<String>| {
        if w.is_empty() {
            return;
        }
        let lower = w.to_lowercase();
        let keep = match lower.split_once(':') {
            Some(("has", v)) if HAS.contains(&v) => {
                f.has.push(v.into());
                false
            }
            Some(("is", v)) if IS.contains(&v) => {
                f.is.push(v.into());
                false
            }
            Some(("mentions", v)) if !v.trim_start_matches('@').is_empty() => {
                f.mentions.push(v.trim_start_matches('@').into());
                false
            }
            Some(("in", v)) if v.starts_with('#') && v.len() > 1 => {
                f.in_names.push(w[4..].to_string());
                false
            }
            Some(("in", v)) if v.starts_with('@') && v.len() > 1 => {
                f.in_dms.push(v[1..].to_string());
                false
            }
            _ => true,
        };
        if keep {
            rest.push(w);
        }
    };
    while let Some(c) = chars.next() {
        if c == '"' {
            // A phrase (maybe after `-`), kept whole with its quotes.
            cur.push('"');
            for x in chars.by_ref() {
                cur.push(x);
                if x == '"' {
                    break;
                }
            }
            if !cur.ends_with('"') || cur.len() == 1 || cur == "-\"" {
                cur.push('"');
            }
            rest.push(std::mem::take(&mut cur));
        } else if c.is_whitespace() {
            take(std::mem::take(&mut cur), &mut f, &mut rest);
        } else {
            cur.push(c);
        }
    }
    take(cur, &mut f, &mut rest);
    let mut q = rest.join(" ");
    // Typing goes on at the end: keep a trailing space as it was.
    if input.ends_with(' ') && !q.is_empty() {
        q.push(' ');
    }
    (q, f)
}

fn parse(input: &str) -> Parsed {
    let mut p = Parsed {
        open: !input.ends_with(' ') && !input.ends_with('"'),
        ..Default::default()
    };
    let mut rest = input.trim();
    if let Some(r) = rest.strip_prefix("any:") {
        p.any = true;
        rest = r.trim_start();
    }
    let mut chars = rest.chars().peekable();
    let mut cur = String::new();
    let flush = |w: &mut String, p: &mut Parsed| {
        if w.is_empty() {
            return;
        }
        let word = std::mem::take(w);
        if let Some(neg) = word.strip_prefix('-').filter(|n| !n.is_empty()) {
            p.not.push((neg.to_string(), false));
            return;
        }
        match word.split_once(':') {
            Some(("kind", v)) if !v.is_empty() => p.kinds.push(v.to_lowercase()),
            Some(("is", v)) if KINDS.contains(&v.to_lowercase().as_str()) => {
                p.kinds.push(v.to_lowercase())
            }
            Some(("on" | "during", v)) if span_ms(v).is_some() => {
                let (a, b) = span_ms(v).unwrap_or_default();
                p.after = Some(p.after.map_or(a, |x| x.max(a)));
                p.before = Some(p.before.map_or(b, |x| x.min(b)));
            }
            Some(("from" | "by", v)) if !v.is_empty() => {
                p.from.push(v.trim_start_matches('@').to_string())
            }
            Some(("in" | "space", v)) if !v.is_empty() => p.space = Some(v.to_string()),
            Some(("before", v)) if day_ms(v).is_some() => p.before = day_ms(v),
            Some(("after", v)) if day_ms(v).is_some() => p.after = day_ms(v),
            _ => p.terms.push((word, false)),
        }
    };
    while let Some(c) = chars.next() {
        if c == '"' {
            let negated = cur == "-";
            if negated {
                cur.clear();
            }
            flush(&mut cur, &mut p);
            let phrase: String = chars.by_ref().take_while(|x| *x != '"').collect();
            if !phrase.trim().is_empty() {
                if negated {
                    p.not.push((phrase, true));
                } else {
                    p.terms.push((phrase, true));
                }
            }
        } else if c.is_whitespace() {
            flush(&mut cur, &mut p);
        } else {
            cur.push(c);
        }
    }
    flush(&mut cur, &mut p);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(
        key: &str,
        kind: &str,
        space: &str,
        title: &str,
        body: &str,
        code: &str,
        author: &str,
    ) -> Doc {
        Doc {
            key: key.into(),
            kind: kind.into(),
            space: space.into(),
            post: key.into(),
            title: title.into(),
            body: body.into(),
            code: code.into(),
            author: author.into(),
            at: now_ms(),
        }
    }

    #[test]
    fn finds_things() {
        let ix = SearchIndex::in_memory().unwrap();
        ix.put(&d(
            "post:1",
            "post",
            "s1",
            "Outbox retry keeps duplicating sends",
            "When the server drops the connection",
            "",
            "@aiko Aiko Tanaka",
        ))
        .unwrap();
        ix.put(&d(
            "comment:2",
            "comment",
            "s1",
            "",
            "見積書を送りました。東京の会議室で。",
            "",
            "@ken Ken Sato",
        ))
        .unwrap();
        ix.put(&d(
            "comment:3",
            "comment",
            "s2",
            "",
            "Here is the fix",
            "fn parse_diff(code: &str)",
            "@ken Ken Sato",
        ))
        .unwrap();
        ix.put(&d(
            "library:Specs/Sync.md",
            "library",
            "",
            "Sync design",
            "Conflict-free replicated outbox",
            "",
            "",
        ))
        .unwrap();
        ix.commit().unwrap();
        let keys = |q: &str| {
            ix.search(q, None, 10)
                .unwrap()
                .0
                .into_iter()
                .map(|h| h.key)
                .collect::<Vec<_>>()
        };
        assert_eq!(keys("duplicat"), vec!["post:1"]); // prefix as you type
        assert_eq!(keys("duplikating "), vec!["post:1"]); // a typo
        assert_eq!(keys("会議室"), vec!["comment:2"]);
        assert_eq!(keys("parse_diff"), vec!["comment:3"]);
        assert_eq!(keys("kind:code fix"), vec!["comment:3"]);
        assert_eq!(keys("from:ken 見積"), vec!["comment:2"]);
        assert_eq!(keys("kind:library outbox"), vec!["library:Specs/Sync.md"]);
        assert!(keys("\"outbox retry\"").contains(&"post:1".to_string()));
        assert_eq!(keys("any: invoice conflict").len(), 1);
        // Not this word, not this phrase.
        assert!(keys("outbox").contains(&"post:1".to_string()));
        assert!(!keys("outbox -duplicating").contains(&"post:1".to_string()));
        assert!(!keys("outbox -\"retry keeps\"").contains(&"post:1".to_string()));
        assert!(keys("outbox -\"retry never\"").contains(&"post:1".to_string()));
        let y = chrono_year();
        assert!(keys(&format!("during:{y} duplicating")).contains(&"post:1".to_string()));
        assert!(keys("during:1999 duplicating").is_empty());
        assert!(keys("on:1999-01-02 duplicating").is_empty());
        assert_eq!(keys("is:code fix"), vec!["comment:3"]);
        let only = ix.search("fix", Some(&["s1".to_string()]), 10).unwrap().0;
        assert!(only.is_empty(), "space filter");
        ix.delete_post("post:1").unwrap();
        ix.commit().unwrap();
        assert!(keys("duplicating").is_empty());
    }

    fn chrono_year() -> i64 {
        // Days since 1970 to a year, near enough for a test (not on 1 Jan).
        let days = now_ms() / 86_400_000;
        1970 + (days * 400 / 146_097)
    }

    #[test]
    fn filters_split_and_dates() {
        let (q, f) = split_filters("has:file is:unread budget in:#design in:@ken mentions:@mia \"next week\" -draft is:post");
        assert_eq!(q, "budget \"next week\" -draft is:post");
        assert_eq!(f.has, vec!["file"]);
        assert_eq!(f.is, vec!["unread"]);
        assert_eq!(f.in_names, vec!["design"]);
        assert_eq!(f.in_dms, vec!["ken"]);
        assert_eq!(f.mentions, vec!["mia"]);
        let (q, f) = split_filters("has:nothing is:pinned ");
        assert_eq!(q, "has:nothing ");
        assert_eq!(f.is, vec!["pinned"]);
        let p = parse("during:2026-02 x");
        assert_eq!(p.after, day_ms("2026-02-01"));
        assert_eq!(p.before, day_ms("2026-03-01"));
        let p = parse("during:2026-12");
        assert_eq!(p.before, day_ms("2027-01-01"));
        let p = parse("on:2026-11-05");
        assert_eq!(p.before.unwrap() - p.after.unwrap(), 86_400_000);
        let p = parse("a -b -\"c d\"");
        assert_eq!(p.terms, vec![("a".to_string(), false)]);
        assert_eq!(
            p.not,
            vec![("b".to_string(), false), ("c d".to_string(), true)]
        );
    }

    #[test]
    fn encrypted_on_disk() {
        let dir = std::env::temp_dir().join(format!("blastfurnace-ix-{}", now_ms()));
        let key = [7u8; 32];
        {
            let ix = SearchIndex::open(&dir, &key).unwrap();
            assert!(ix.needs_rebuild());
            ix.put(&d(
                "post:1",
                "post",
                "s1",
                "Supersecretword title",
                "",
                "",
                "",
            ))
            .unwrap();
            ix.commit().unwrap();
        }
        for e in std::fs::read_dir(&dir).unwrap() {
            let bytes = std::fs::read(e.unwrap().path()).unwrap_or_default();
            assert!(!String::from_utf8_lossy(&bytes)
                .to_lowercase()
                .contains("supersecretword"));
        }
        let ix = SearchIndex::open(&dir, &key).unwrap();
        assert!(!ix.needs_rebuild());
        assert_eq!(ix.search("supersecretword", None, 5).unwrap().0.len(), 1);
        let other = SearchIndex::open(&dir, &[8u8; 32]).unwrap();
        assert!(other.needs_rebuild(), "the wrong key starts over");
        let _ = std::fs::remove_dir_all(dir);
    }
}
