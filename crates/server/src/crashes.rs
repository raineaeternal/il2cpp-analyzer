//! What happens to a crash after it is uploaded.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};

use crate::analysis::Analyzer;
use crate::db::{Db, Summary};
use crate::search::{Filter, Search};
use crate::upload::Upload;

/// How many crashes to add to the search index before they are written to disk.
const INDEX_BATCH: usize = 500;

#[derive(Clone)]
pub struct Crashes {
    pub db: Db,
    pub analyzer: Arc<Analyzer>,
    search: Arc<Search>,
}

impl Crashes {
    /// Opens the search index, or creates it if there is no usable one. A new
    /// index is empty until `catch_up`.
    pub async fn open(db: Db, analyzer: Arc<Analyzer>, index: &Path) -> Result<Self> {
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
            analyzer,
            search: Arc::new(search),
        })
    }

    /// Stores a crash and returns its ID. The mod waits only 3 seconds for the
    /// ID, so the rest happens afterwards.
    pub async fn upload(&self, upload: &Upload) -> Result<String> {
        let id = self.db.insert(upload).await?;
        let (crashes, ids) = (self.clone(), [id.clone()]);
        tokio::spawn(async move {
            let result = async {
                analyze(&crashes.db, &crashes.analyzer, &ids[0]).await?;
                crashes.index(&ids).await
            };
            // `catch_up` tries again.
            if let Err(e) = result.await {
                eprintln!("{e:#}");
            }
        });
        Ok(id)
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
            if let Err(e) = analyze(&self.db, &self.analyzer, &id).await {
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

/// Analyzes a stored crash. Can be repeated at any time. The crash has to be
/// indexed again afterwards, which `catch_up` does.
pub async fn analyze(db: &Db, analyzer: &Analyzer, id: &str) -> Result<()> {
    let Some(crash) = db.unanalyzed(id).await? else {
        return Ok(()); // Deleted in the meantime.
    };
    let analysis = analyzer.crash(crash).await;
    let analysis = analysis.with_context(|| format!("Cannot analyze crash {id}"))?;
    db.set_analysis(id, &analysis).await
}
