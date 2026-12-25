//! Schema, tokenizer and commit record of the Tantivy word index (#14194).
//!
//! Why: the same chunks must match as with the in-memory BM25 index, so the
//! index is built from the shipped `tokenize()` over the shipped document text.
//! What: [`schema`] and [`Fields`] (body, chunk id, filter fields),
//! [`CodeTokenizer`], and [`CommitRecord`], the payload every disk commit
//! carries. The record is what an open is checked against.
//! Test: `core::lexical::tests`.

use std::sync::OnceLock;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tantivy::schema::{
    BytesOptions, Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions,
};
use tantivy::tokenizer::{Token, TokenStream, Tokenizer};
use tantivy::{Index, IndexWriter, TantivyDocument, Term};
use trusty_common::bm25::tokenize;

use super::filter;
use super::Changes;
use crate::core::corpus::ChangeStamp;

const TOKENIZER: &str = "code";
/// Tantivy drops longer tokens when it indexes, so queries drop them too.
const MAX_TOKEN_BYTES: usize = 65_530;
/// Bump when the schema or the meaning of a field changes; forces a rebuild.
const FORMAT: u32 = 1;

/// The fields a query or a write names.
#[derive(Clone, Copy, Debug)]
pub(super) struct Fields {
    pub(super) body: Field,
    pub(super) id: Field,
    pub(super) prefix: Field,
    pub(super) dirs: Field,
}

/// The index schema. Nothing is stored; chunk text stays in redb only.
pub(super) fn schema() -> Schema {
    let text = |tokenizer: &str, option, lengths| {
        TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(tokenizer)
                .set_index_option(option)
                .set_fieldnorms(lengths),
        )
    };
    let mut b = Schema::builder();
    // `tokenize` removes repeats, so term counts would all be 1.
    b.add_text_field("body", text(TOKENIZER, IndexRecordOption::Basic, true));
    b.add_bytes_field("id", BytesOptions::default().set_indexed().set_fast());
    b.add_text_field("prefix", text("raw", IndexRecordOption::Basic, false));
    let positions = IndexRecordOption::WithFreqsAndPositions;
    b.add_text_field("dirs", text("raw", positions, false));
    b.build()
}

/// Register the code tokenizer on a created or opened index.
pub(super) fn register(index: &Index) {
    index.tokenizers().register(TOKENIZER, CodeTokenizer);
}

impl Fields {
    pub(super) fn of(schema: &Schema) -> Result<Self> {
        let get = |n: &str| schema.get_field(n).with_context(|| format!("field {n}"));
        Ok(Self {
            body: get("body")?,
            id: get("id")?,
            prefix: get("prefix")?,
            dirs: get("dirs")?,
        })
    }

    pub(super) fn id_term(&self, id: &str) -> Term {
        Term::from_field_bytes(self.id, id.as_bytes())
    }

    /// The query's words, with the tokens Tantivy never indexes left out.
    pub(super) fn body_terms(&self, text: &str) -> Vec<Term> {
        tokenize(text)
            .iter()
            .filter(|t| t.len() <= MAX_TOKEN_BYTES)
            .map(|t| Term::from_field_text(self.body, t))
            .collect()
    }

    pub(super) fn add(&self, writer: &IndexWriter, id: &str, text: &str) -> Result<()> {
        let mut doc = TantivyDocument::new();
        doc.add_text(self.body, text);
        doc.add_bytes(self.id, id.as_bytes());
        for p in filter::prefix_terms(id) {
            doc.add_text(self.prefix, p);
        }
        doc.add_pre_tokenized_text(self.dirs, filter::dir_tokens(id));
        writer.add_document(doc)?;
        Ok(())
    }

    /// Replace or remove each changed chunk.
    pub(super) fn apply(&self, writer: &IndexWriter, changes: &Changes) -> Result<()> {
        for (id, text) in changes {
            writer.delete_term(self.id_term(id));
            if let Some(text) = text {
                self.add(writer, id, text)?;
            }
        }
        Ok(())
    }
}

/// Tantivy tokenizer that emits exactly `trusty_common::bm25::tokenize(text)`.
#[derive(Clone, Default)]
struct CodeTokenizer;

struct CodeTokenStream {
    tokens: Vec<Token>,
    /// Tokens handed out so far; the current one is `next - 1`.
    next: usize,
    placeholder: Token,
}

impl Tokenizer for CodeTokenizer {
    type TokenStream<'a> = CodeTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        let tokens = tokenize(text)
            .into_iter()
            .enumerate()
            .map(|(position, text)| Token {
                offset_from: 0,
                offset_to: 0,
                position,
                text,
                position_length: 1,
            })
            .collect();
        CodeTokenStream {
            tokens,
            next: 0,
            placeholder: Token::default(),
        }
    }
}

impl TokenStream for CodeTokenStream {
    fn advance(&mut self) -> bool {
        let more = self.next < self.tokens.len();
        self.next += usize::from(more);
        more
    }

    fn token(&self) -> &Token {
        let current = self.next.checked_sub(1);
        current
            .and_then(|i| self.tokens.get(i))
            .unwrap_or(&self.placeholder)
    }

    fn token_mut(&mut self) -> &mut Token {
        match self.next.checked_sub(1) {
            Some(i) if i < self.tokens.len() => &mut self.tokens[i],
            _ => &mut self.placeholder,
        }
    }
}

/// Fingerprint of the tokenizer: a changed output forces a rebuild.
fn tokenizer_fingerprint() -> &'static str {
    static FINGERPRINT: OnceLock<String> = OnceLock::new();
    FINGERPRINT.get_or_init(|| {
        let sample = "HTTPSClient parseV2Token snake_case_name x86_64 Größe 変数 a.b::c \
                      fooBar123baz ABCDef 0x1F getURLForID émile";
        let digest = Sha256::digest(tokenize(sample).join("\n"));
        digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
    })
}

/// What a disk commit says about itself, stored as its payload.
///
/// Why: files that open cleanly can still describe another state of redb.
/// What: format and tokenizer fingerprint, the redb change the commit covers,
/// the live chunk count, the redb rows that could not be read, and whether the
/// commit describes a whole corpus (`false` while a forced reindex runs).
/// Test: `a_changed_commit_record_is_rejected`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct CommitRecord {
    format: u32,
    tokenizer: String,
    stamp: String,
    pub(super) live: u64,
    pub(super) unreadable: u64,
    pub(super) complete: bool,
}

impl CommitRecord {
    pub(super) fn new(stamp: &ChangeStamp, live: u64, unreadable: u64, complete: bool) -> Self {
        Self {
            format: FORMAT,
            tokenizer: tokenizer_fingerprint().to_string(),
            stamp: stamp.to_string(),
            live,
            unreadable,
            complete,
        }
    }

    pub(super) fn to_payload(&self) -> Result<String> {
        serde_json::to_string(self).context("encode the commit record")
    }

    /// `Err` with the reason when this record does not describe `expected`.
    pub(super) fn check(&self, expected: &ChangeStamp) -> Result<(), String> {
        let now = Self::new(expected, self.live, self.unreadable, true);
        if self.format != now.format {
            return Err(format!("index format {} is not {FORMAT}", self.format));
        }
        if self.tokenizer != now.tokenizer {
            return Err("the tokenizer changed".to_string());
        }
        if self.stamp != now.stamp {
            return Err(format!(
                "the files cover change {}, redb is at {}",
                self.stamp, now.stamp
            ));
        }
        if !self.complete {
            return Err("the last commit was made during a reindex".to_string());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The index sees the same words as the in-memory BM25 index.
    #[test]
    fn the_tokenizer_emits_the_shipped_tokens() {
        let text = "fn parseHTTP2Request(x: u8) // Größe parse";
        let mut tokenizer = CodeTokenizer;
        let mut stream = tokenizer.token_stream(text);
        let mut seen = Vec::new();
        while stream.advance() {
            seen.push(stream.token().text.clone());
        }
        assert_eq!(seen, tokenize(text));
    }

    /// Every field of the record that can disagree is a reason to rebuild.
    #[test]
    fn a_changed_commit_record_is_rejected() {
        let stamp = ChangeStamp::first();
        let good = CommitRecord::new(&stamp, 3, 0, true);
        assert_eq!(good.check(&stamp), Ok(()));
        assert!(good.check(&stamp.next()).is_err(), "another change");
        assert!(good.check(&ChangeStamp::first()).is_err(), "another corpus");
        let bad = [
            CommitRecord {
                format: FORMAT + 1,
                ..good.clone()
            },
            CommitRecord {
                tokenizer: "x".into(),
                ..good.clone()
            },
            CommitRecord {
                complete: false,
                ..good
            },
        ];
        for record in bad {
            assert!(record.check(&stamp).is_err(), "{record:?}");
        }
    }
}
