//! What happens to a crash after it is uploaded.

use std::path::Path;
use std::sync::{Arc, RwLock};

use analyzer::{Symbols, stacktrace};
use anyhow::{Context, Result};
use tokio::sync::Semaphore;

use crate::db::{Analysis, Db, Summary, Unanalyzed};
use crate::search::{Filter, Search};
use crate::upload::Upload;

/// Each analysis can need 100 MB, so many uploads at once must wait.
const PARALLEL_ANALYSES: usize = 2;

/// How many crashes to add to the search index before they are written to disk.
const INDEX_BATCH: usize = 500;

#[derive(Clone)]
pub struct Crashes {
    pub db: Db,
    pub symbols: Arc<RwLock<Symbols>>,
    search: Arc<Search>,
    analyses: Arc<Semaphore>,
}

impl Crashes {
    /// Opens the search index, or creates it if there is no usable one. A new
    /// index is empty until `catch_up`.
    pub async fn open(db: Db, symbols: Symbols, index: &Path) -> Result<Self> {
        let search = match Search::open(index)? {
            Some(search) => search,
            None => {
                // First, so an interruption here cannot leave an empty index
                // that looks complete.
                db.clear_indexed().await?;
                Search::create(index)?
            }
        };
        Ok(Self {
            db,
            symbols: Arc::new(RwLock::new(symbols)),
            search: Arc::new(search),
            analyses: Arc::new(Semaphore::new(PARALLEL_ANALYSES)),
        })
    }

    /// Stores a crash and returns its ID. It is not analyzed yet, because the
    /// mod waits only 3 seconds for the ID.
    pub async fn save(&self, upload: &Upload) -> Result<String> {
        self.db.insert(upload).await
    }

    /// Analyzes a stored crash. Can be repeated at any time.
    pub async fn analyze(&self, id: &str) -> Result<()> {
        let _permit = self.analyses.acquire().await?;
        let Some(crash) = self.db.unanalyzed(id).await? else {
            return Ok(()); // Deleted in the meantime.
        };
        let symbols = self.symbols.clone();
        // On its own thread, so it does not block other requests, and a panic
        // on a damaged symbol file ends only this analysis.
        let analysis = tokio::task::spawn_blocking(move || {
            let symbols = symbols.read().unwrap_or_else(|e| e.into_inner());
            analyze(crash, &symbols)
        })
        .await
        .with_context(|| format!("Analysis of crash {id} failed"))?;
        self.db.set_analysis(id, &analysis).await
    }

    /// Adds stored crashes to the search index.
    pub async fn index(&self, ids: &[String]) -> Result<()> {
        for ids in ids.chunks(INDEX_BATCH) {
            for id in ids {
                // One at a time, because a crash can have many megabytes.
                if let Some(crash) = self.db.searchable(id).await? {
                    self.with_search(move |search| search.add(&crash)).await?;
                }
            }
            self.with_search(Search::commit).await?;
            self.db.set_indexed(ids).await?;
        }
        Ok(())
    }

    /// Finishes what was interrupted or failed, fills a new search index, and
    /// removes deleted crashes from it. Runs at the start and then every hour.
    pub async fn catch_up(&self) -> Result<()> {
        for id in self.db.interrupted().await? {
            if let Err(e) = self.analyze(&id).await {
                eprintln!("{e:#}");
            }
        }
        self.index(&self.db.unindexed().await?).await?;
        // Crashes are only deleted by age.
        if let Some(date) = self.db.oldest_upload_date().await? {
            self.with_search(move |search| search.remove_before(date))
                .await?;
        }
        Ok(())
    }

    /// The crashes that match, newest first.
    pub async fn find(&self, filter: Filter) -> Result<Vec<Summary>> {
        let ids = self.with_search(move |search| search.find(&filter)).await?;
        self.db.summaries(&ids).await
    }

    /// The search index blocks while it reads and writes files.
    async fn with_search<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Search) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let search = self.search.clone();
        tokio::task::spawn_blocking(move || work(&search)).await?
    }
}

fn analyze(crash: Unanalyzed, symbols: &Symbols) -> Analysis {
    let game_version = crash
        .game_version
        .or_else(|| symbols.beat_saber_version(crash.lib_il2cpp_build_id.as_deref()?))
        .or_else(|| stacktrace::beat_saber_version(&crash.original, symbols));
    let stacktrace = stacktrace::analyze(&crash.original, symbols);
    // Some stack traces cannot be split. They are still shown as a whole.
    let sections = stacktrace::split(&stacktrace)
        .inspect_err(|e| eprintln!("{e:#}"))
        .ok();
    let (header, backtrace) = sections.map_or((None, None), |s| (Some(s.header), s.backtrace));
    Analysis {
        stacktrace,
        game_version,
        header,
        backtrace,
    }
}
