// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Tokenizer for text in any language, including Japanese, Chinese and Korean.
//!
//! * Text is NFKC-normalized and lowercased, so full-width `ＡＢＣ１２３` matches
//!   `abc123` and half-width katakana matches full-width.
//! * Runs of letters and digits in space-separated scripts become words.
//! * Runs of CJK characters (Han, Hiragana, Katakana, Hangul), which have no
//!   spaces, become overlapping character bigrams (`東京都` → `東京`, `京都`)
//!   plus the run's final character on its own. Bigrams need no dictionary, work
//!   for every CJK language and for names, and a quoted or multi-character
//!   query is matched as a phrase of bigrams, so word order is respected.

use tantivy::tokenizer::{Token, TokenStream, Tokenizer};
use unicode_normalization::UnicodeNormalization;

pub const NAME: &str = "mc_text";
const MAX_WORD: usize = 64;

#[derive(Clone, Default)]
pub struct TextTokenizer;

pub struct VecTokenStream {
    tokens: Vec<Token>,
    cur: usize,
}

impl TokenStream for VecTokenStream {
    fn advance(&mut self) -> bool {
        if self.cur < self.tokens.len() {
            self.cur += 1;
            true
        } else {
            false
        }
    }
    fn token(&self) -> &Token {
        &self.tokens[self.cur - 1]
    }
    fn token_mut(&mut self) -> &mut Token {
        &mut self.tokens[self.cur - 1]
    }
}

/// Characters written without spaces between words.
pub fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF   // Hiragana, Katakana
        | 0x31F0..=0x31FF // Katakana phonetic extensions
        | 0x3400..=0x4DBF // CJK Extension A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0x20000..=0x3134F // Extensions B–G
        | 0xAC00..=0xD7AF // Hangul syllables
        | 0x1100..=0x11FF // Hangul Jamo
        | 0x3130..=0x318F // Hangul compatibility Jamo
    ) || c == 'ー'
        || c == '々'
}

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    Word,
    Cjk,
    Other,
}

fn kind(c: char) -> Kind {
    if is_cjk(c) {
        Kind::Cjk
    } else if c.is_alphanumeric() {
        Kind::Word
    } else {
        Kind::Other
    }
}

/// Normalized characters with the byte offsets of the original character.
fn normalized(text: &str) -> Vec<(char, usize, usize)> {
    let mut out = Vec::with_capacity(text.len());
    for (i, c) in text.char_indices() {
        let end = i + c.len_utf8();
        if c.is_ascii() {
            out.push((c.to_ascii_lowercase(), i, end));
            continue;
        }
        for n in std::iter::once(c).nfkc() {
            for l in n.to_lowercase() {
                out.push((l, i, end));
            }
        }
    }
    out
}

pub fn tokenize(text: &str) -> Vec<Token> {
    let chars = normalized(text);
    let mut tokens = Vec::new();
    let mut pos = 0usize;
    let mut push = |text: String, from: usize, to: usize, tokens: &mut Vec<Token>| {
        tokens.push(Token {
            offset_from: from,
            offset_to: to,
            position: pos,
            text,
            position_length: 1,
        });
        pos += 1;
    };
    let mut i = 0;
    while i < chars.len() {
        let k = kind(chars[i].0);
        let start = i;
        while i < chars.len() && kind(chars[i].0) == k {
            i += 1;
        }
        let run = &chars[start..i];
        match k {
            Kind::Other => {}
            Kind::Word => {
                if run.len() <= MAX_WORD {
                    let w: String = run.iter().map(|c| c.0).collect();
                    push(w, run[0].1, run[run.len() - 1].2, &mut tokens);
                }
            }
            Kind::Cjk => {
                for pair in run.windows(2) {
                    push(
                        [pair[0].0, pair[1].0].iter().collect(),
                        pair[0].1,
                        pair[1].2,
                        &mut tokens,
                    );
                }
                let last = run[run.len() - 1];
                push(last.0.to_string(), last.1, last.2, &mut tokens);
            }
        }
    }
    tokens
}

impl Tokenizer for TextTokenizer {
    type TokenStream<'a> = VecTokenStream;
    fn token_stream<'a>(&'a mut self, text: &'a str) -> VecTokenStream {
        VecTokenStream {
            tokens: tokenize(text),
            cur: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        tokenize(s).into_iter().map(|t| t.text).collect()
    }

    #[test]
    fn latin_words() {
        assert_eq!(
            words("Hello, World! re:Invoice-2005"),
            vec!["hello", "world", "re", "invoice", "2005"]
        );
    }

    #[test]
    fn full_width_normalizes() {
        assert_eq!(words("ＡＢＣ１２３"), vec!["abc123"]);
        assert_eq!(words("ﾒｰﾙ"), words("メール"));
    }

    #[test]
    fn cjk_bigrams() {
        assert_eq!(words("東京都"), vec!["東京", "京都", "都"]);
        assert_eq!(
            words("会議 meeting 서울"),
            vec!["会議", "議", "meeting", "서울", "울"]
        );
    }

    #[test]
    fn positions_are_sequential() {
        let t = tokenize("見積書をお送りします");
        for (i, tok) in t.iter().enumerate() {
            assert_eq!(tok.position, i);
        }
    }
}

/// A unit of a search query after tokenizing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryToken {
    /// A word in a space-separated script: matched exactly, by prefix or fuzzily.
    Word(String),
    /// A CJK run of two or more characters: its bigrams, matched as a phrase.
    Cjk(Vec<String>),
    /// A single CJK character: matched as a prefix of indexed bigrams.
    CjkChar(String),
}

/// Tokenize query text so it lines up with what [`tokenize`] put in the index.
pub fn query_tokens(text: &str) -> Vec<QueryToken> {
    let chars = normalized(text);
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let k = kind(chars[i].0);
        let start = i;
        while i < chars.len() && kind(chars[i].0) == k {
            i += 1;
        }
        let run: Vec<char> = chars[start..i].iter().map(|c| c.0).collect();
        match k {
            Kind::Other => {}
            Kind::Word if run.len() <= MAX_WORD => out.push(QueryToken::Word(run.iter().collect())),
            Kind::Word => {}
            Kind::Cjk if run.len() == 1 => out.push(QueryToken::CjkChar(run[0].to_string())),
            Kind::Cjk => out.push(QueryToken::Cjk(
                run.windows(2).map(|p| p.iter().collect()).collect(),
            )),
        }
    }
    out
}

#[cfg(test)]
mod query_tests {
    use super::*;

    #[test]
    fn query_groups() {
        assert_eq!(
            query_tokens("東京 会議室 都 invoice"),
            vec![
                QueryToken::Cjk(vec!["東京".into()]),
                QueryToken::Cjk(vec!["会議".into(), "議室".into()]),
                QueryToken::CjkChar("都".into()),
                QueryToken::Word("invoice".into()),
            ]
        );
    }
}
