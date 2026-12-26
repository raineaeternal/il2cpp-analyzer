//! The search index. It is a copy of part of the crashes table, so it can be
//! deleted at any time.

pub mod query;
mod words;

use std::fs;
use std::ops::Bound;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use tantivy::collector::{Count, TopDocs};
use tantivy::directory::MmapDirectory;
use tantivy::query::{
    AllQuery, BooleanQuery, FuzzyTermQuery, Occur, PhraseQuery, Query as IndexQuery, RangeQuery,
    RegexQuery, TermQuery,
};
use tantivy::schema::{
    FAST, INDEXED, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing, TextOptions, Value,
};
use tantivy::tokenizer::{LowerCaser, RawTokenizer, TextAnalyzer, TokenizerManager};
use tantivy::{
    Index, IndexReader, IndexWriter, Order, ReloadPolicy, TantivyDocument, TantivyError, Term,
};

use crate::db::Searchable;
use query::{Fields, Query};

// A change of these names makes the server build the index again. Give a
// tokenizer a new name if it splits text in another way than before.
const WORDS: &str = "words1";
const WHOLE: &str = "whole1";

const WRITER_MEMORY: usize = 30_000_000;

/// The same limit as in Elasticsearch.
const MAX_RESULTS: usize = 10_000;

/// Which crashes to find. Empty fields find everything.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub search: Option<String>,
    pub user_id: Option<String>,
    pub game_version: Option<String>,
    pub uploaded_after: Option<DateTime<Utc>>,
    pub limit: usize,
}

pub struct Search {
    index: Index,
    reader: IndexReader,
    writer: Mutex<IndexWriter>,
}

fn schema() -> Schema {
    let text = |tokenizer, record| {
        TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(tokenizer)
                .set_index_option(record)
                .set_fieldnorms(false),
        )
    };
    let words = || text(WORDS, IndexRecordOption::WithFreqsAndPositions);
    let mut schema = Schema::builder();
    schema.add_text_field("crashId", STRING | STORED);
    schema.add_i64_field("uploadDate", INDEXED | FAST);
    schema.add_text_field("gameVersion", text(WHOLE, IndexRecordOption::Basic));
    for name in [
        "userId",
        "log",
        "header",
        "backtrace",
        "mods.name",
        "mods.version",
    ] {
        schema.add_text_field(name, words());
    }
    // The names of the fields that a crash has, for _exists_.
    schema.add_text_field("fields", STRING);
    schema.build()
}

fn tokenizers() -> TokenizerManager {
    let tokenizers = TokenizerManager::default();
    let words = TextAnalyzer::builder(words::Words).filter(LowerCaser);
    let whole = TextAnalyzer::builder(RawTokenizer::default()).filter(LowerCaser);
    tokenizers.register(WORDS, words.build());
    tokenizers.register(WHOLE, whole.build());
    tokenizers
}

impl Search {
    /// Opens the index in this directory. Returns `None` if there is none, or
    /// if it is damaged or from another version. Use `create` in that case.
    pub fn open(path: &Path) -> Result<Option<Self>> {
        if !path.join("meta.json").exists() {
            return Ok(None);
        }
        let index = match Index::open_in_dir(path) {
            Ok(index) if index.schema() == schema() => index,
            Ok(_)
            | Err(
                TantivyError::DataCorruption(_)
                | TantivyError::IncompatibleIndex(_)
                | TantivyError::SchemaError(_),
            ) => return Ok(None),
            Err(e) => return Err(e).context("Cannot open the search index"),
        };
        Self::new(index).map(Some)
    }

    /// Creates an empty index, and deletes an old one in the same directory.
    pub fn create(path: &Path) -> Result<Self> {
        // Without this file it is not an index, so leave the directory alone.
        if path.join("meta.json").exists() {
            fs::remove_dir_all(path)?;
        }
        fs::create_dir_all(path)?;
        let directory = MmapDirectory::open(path)?;
        Self::new(
            Index::builder()
                .schema(schema())
                .open_or_create(directory)?,
        )
    }

    fn new(mut index: Index) -> Result<Self> {
        index.set_tokenizers(tokenizers());
        let reader = index
            .reader_builder()
            // Reloaded after each commit, so no thread has to watch the files.
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        let writer = index
            .writer_with_num_threads(1, WRITER_MEMORY)
            .context("Cannot write the search index. Is another server running?")?;
        Ok(Self {
            index,
            reader,
            writer: Mutex::new(writer),
        })
    }

    fn writer(&self) -> MutexGuard<'_, IndexWriter> {
        self.writer.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds or replaces a crash. It can be found after `commit`.
    pub fn add(&self, crash: &Searchable) -> Result<()> {
        let schema = self.index.schema();
        let mut document = TantivyDocument::default();
        document.add_text(schema.get_field("crashId")?, &crash.crash_id);
        let date = crash.upload_date.timestamp_millis();
        document.add_i64(schema.get_field("uploadDate")?, date);

        let mut texts = vec![("userId", crash.user_id.as_str())];
        for (name, text) in [
            ("gameVersion", &crash.game_version),
            ("log", &crash.log),
            ("header", &crash.header),
            ("backtrace", &crash.backtrace),
        ] {
            texts.extend(text.as_deref().map(|text| (name, text)));
        }
        let mods = crash.mods.as_ref().and_then(|mods| mods.as_array());
        for item in mods.into_iter().flatten() {
            for (name, key) in [("mods.name", "name"), ("mods.version", "version")] {
                texts.extend(item[key].as_str().map(|text| (name, text)));
            }
        }
        let mut names: Vec<&str> = Vec::new();
        for (name, text) in texts {
            document.add_text(schema.get_field(name)?, text);
            if !text.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
        for name in names {
            document.add_text(schema.get_field("fields")?, name);
        }

        let writer = self.writer();
        writer.delete_term(self.term("crashId", &crash.crash_id)?);
        writer.add_document(document)?;
        Ok(())
    }

    pub fn commit(&self) -> Result<()> {
        self.writer().commit()?;
        Ok(self.reader.reload()?)
    }

    /// Removes crashes that were uploaded before this date.
    pub fn remove_before(&self, date: DateTime<Utc>) -> Result<()> {
        let field = self.index.schema().get_field("uploadDate")?;
        let end = Term::from_field_i64(field, date.timestamp_millis());
        let query = RangeQuery::new(Bound::Unbounded, Bound::Excluded(end));
        if self.reader.searcher().search(&query, &Count)? > 0 {
            self.writer().delete_query(Box::new(query))?;
            self.commit()?;
        }
        Ok(())
    }

    /// The IDs of the crashes that match, newest first.
    pub fn find(&self, filter: &Filter) -> Result<Vec<String>> {
        let limit = filter.limit.min(MAX_RESULTS);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut queries: Vec<Box<dyn IndexQuery>> = Vec::new();
        if let Some(search) = &filter.search {
            queries.push(self.build(&query::parse(search)?)?);
        }
        for (name, text) in [
            ("userId", &filter.user_id),
            ("gameVersion", &filter.game_version),
        ] {
            if let Some(text) = text {
                queries.push(self.phrase(name, text, 0)?);
            }
        }
        if let Some(date) = filter.uploaded_after {
            let field = self.index.schema().get_field("uploadDate")?;
            let start = Term::from_field_i64(field, date.timestamp_millis());
            let range = RangeQuery::new(Bound::Included(start), Bound::Unbounded);
            queries.push(Box::new(range));
        }
        if queries.is_empty() {
            queries.push(Box::new(AllQuery));
        }

        let searcher = self.reader.searcher();
        let newest =
            TopDocs::with_limit(limit).order_by_fast_field::<i64>("uploadDate", Order::Desc);
        let crash_id = self.index.schema().get_field("crashId")?;
        let mut ids = Vec::new();
        for (_, address) in searcher.search(&BooleanQuery::intersection(queries), &newest)? {
            let document: TantivyDocument = searcher.doc(address)?;
            let id = document.get_first(crash_id).and_then(|id| id.as_str());
            ids.extend(id.map(str::to_owned));
        }
        Ok(ids)
    }

    /// Text without any words, such as `...`, matches nothing.
    fn build(&self, query: &Query) -> Result<Box<dyn IndexQuery>> {
        Ok(match query {
            Query::All => Box::new(AllQuery),
            Query::Exists(fields) => {
                any(fields, |name| Ok(term_query(self.term("fields", name)?)))?
            }
            Query::Words(fields, text) => any(fields, |name| {
                let terms = self.terms(name, text)?;
                Ok(union(terms.into_iter().map(term_query).collect()))
            })?,
            Query::Phrase(fields, text, slop) => {
                any(fields, |name| self.phrase(name, text, *slop))?
            }
            Query::Pattern(fields, pattern) => any(fields, |name| {
                let field = self.index.schema().get_field(name)?;
                let query = RegexQuery::from_pattern(pattern, field)
                    .context("The word with * or ? is too complex")?;
                Ok(Box::new(query))
            })?,
            Query::Fuzzy(fields, text, typos) => any(fields, |name| {
                let typos = typos.unwrap_or(match text.chars().count() {
                    0..=2 => 0,
                    3..=5 => 1,
                    _ => 2,
                });
                let term = self.term(name, &text.to_lowercase())?;
                Ok(Box::new(FuzzyTermQuery::new(term, typos, true)))
            })?,
            Query::List(clauses) => {
                let mut queries: Vec<(Occur, Box<dyn IndexQuery>)> = Vec::new();
                for (occur, query) in clauses {
                    let occur = match occur {
                        query::Occur::Should => Occur::Should,
                        query::Occur::Must => Occur::Must,
                        query::Occur::MustNot => Occur::MustNot,
                    };
                    queries.push((occur, self.build(query)?));
                }
                // NOT removes something from the other results, so it needs some.
                if queries.iter().all(|(occur, _)| *occur == Occur::MustNot) {
                    queries.push((Occur::Must, Box::new(AllQuery)));
                }
                Box::new(BooleanQuery::new(queries))
            }
        })
    }

    fn term(&self, name: &str, text: &str) -> Result<Term> {
        Ok(Term::from_field_text(
            self.index.schema().get_field(name)?,
            text,
        ))
    }

    /// The words of a text, as they are in the index of this field.
    fn terms(&self, name: &str, text: &str) -> Result<Vec<Term>> {
        let field = self.index.schema().get_field(name)?;
        let mut terms = Vec::new();
        self.index
            .tokenizer_for_field(field)?
            .token_stream(text)
            .process(&mut |token| terms.push(Term::from_field_text(field, &token.text)));
        Ok(terms)
    }

    fn phrase(&self, name: &str, text: &str, slop: u32) -> Result<Box<dyn IndexQuery>> {
        let terms = self.terms(name, text)?;
        // A phrase needs at least two words.
        if terms.len() < 2 {
            return Ok(union(terms.into_iter().map(term_query).collect()));
        }
        let mut query = PhraseQuery::new(terms);
        query.set_slop(slop);
        Ok(Box::new(query))
    }
}

fn term_query(term: Term) -> Box<dyn IndexQuery> {
    Box::new(TermQuery::new(term, IndexRecordOption::Basic))
}

/// Matches if one of the queries matches.
fn union(queries: Vec<Box<dyn IndexQuery>>) -> Box<dyn IndexQuery> {
    Box::new(BooleanQuery::union(queries))
}

/// Matches if one of the fields matches.
fn any(
    fields: Fields,
    query: impl Fn(&str) -> Result<Box<dyn IndexQuery>>,
) -> Result<Box<dyn IndexQuery>> {
    let queries: Result<_> = fields.iter().map(|name| query(name)).collect();
    Ok(union(queries?))
}
