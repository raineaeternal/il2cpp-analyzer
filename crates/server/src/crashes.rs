//! What happens to a crash after it is uploaded.

use std::sync::{Arc, RwLock};

use analyzer::{Symbols, stacktrace};
use anyhow::{Context, Result};
use tokio::sync::Semaphore;

use crate::db::{Analysis, Db, Unanalyzed};
use crate::upload::Upload;

/// Each analysis can need 100 MB, so many uploads at once must wait.
const PARALLEL_ANALYSES: usize = 2;

#[derive(Clone)]
pub struct Crashes {
    pub db: Db,
    pub symbols: Arc<RwLock<Symbols>>,
    analyses: Arc<Semaphore>,
}

impl Crashes {
    pub fn new(db: Db, symbols: Symbols) -> Self {
        Self {
            db,
            symbols: Arc::new(RwLock::new(symbols)),
            analyses: Arc::new(Semaphore::new(PARALLEL_ANALYSES)),
        }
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
