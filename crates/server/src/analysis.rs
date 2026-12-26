//! Runs the analyzer for the server. Gets missing symbol files first.

use std::collections::HashMap;
use std::sync::Arc;

use analyzer::symbols::Kind;
use analyzer::{Symbols, stacktrace};
use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;

use crate::db::{Analysis, Unanalyzed};
use crate::downloads::Downloads;
use crate::files::SymbolFiles;

/// Each analysis can need 100 MB, so many at once must wait.
const PARALLEL_ANALYSES: usize = 2;

pub struct Analyzer {
    pub files: Arc<SymbolFiles>,
    pub downloads: Downloads,
    permits: Semaphore,
}

impl Analyzer {
    pub fn new(files: Arc<SymbolFiles>, downloads: Downloads) -> Self {
        Self {
            files,
            downloads,
            permits: Semaphore::new(PARALLEL_ANALYSES),
        }
    }

    pub async fn stacktrace(&self, stacktrace: String) -> Result<String> {
        let build_ids = build_ids(&stacktrace);
        self.run(build_ids, move |symbols| {
            stacktrace::analyze(&stacktrace, symbols)
        })
        .await
    }

    pub async fn crash(&self, crash: Unanalyzed) -> Result<Analysis> {
        let build_ids = build_ids(&crash.original);
        self.run(build_ids, move |symbols| analyze(crash, symbols))
            .await
    }

    /// Looks up addresses. The result has the same build IDs and addresses as
    /// keys, and for each build ID the `type` of the symbol file: 1 for a
    /// function list, 2 for a library with debug info.
    pub async fn lookup(&self, addresses: HashMap<String, Vec<Value>>) -> Result<Value> {
        let build_ids = addresses.keys().cloned().collect();
        self.run(build_ids, move |symbols| {
            let mut result = Map::new();
            for (build_id, addresses) in addresses {
                match lookup(&build_id, &addresses, symbols) {
                    Ok(Some(found)) => {
                        result.insert(build_id, found.into());
                    }
                    Ok(None) => {}
                    Err(e) => eprintln!("{e:#}"),
                }
            }
            result.into()
        })
        .await
    }

    async fn run<T: Send + 'static>(
        &self,
        build_ids: Vec<String>,
        work: impl FnOnce(&Symbols) -> T + Send + 'static,
    ) -> Result<T> {
        self.downloads.get_missing(&build_ids).await;
        let _permit = self.permits.acquire().await?;
        let symbols = self.files.symbols();
        // On its own thread, so it does not block other requests, and a panic
        // on a damaged symbol file ends only this analysis.
        tokio::task::spawn_blocking(move || work(&symbols))
            .await
            .context("The analysis failed")
    }
}

fn build_ids(stacktrace: &str) -> Vec<String> {
    stacktrace::addresses(stacktrace).into_keys().collect()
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

fn lookup(
    build_id: &str,
    addresses: &[Value],
    symbols: &Symbols,
) -> Result<Option<Map<String, Value>>> {
    let kind = match symbols.kind(build_id) {
        Some(Kind::Json) => 1,
        Some(Kind::So { .. }) => 2,
        None => return Ok(None),
    };
    // The address as it was sent, and its value.
    let addresses: Vec<(String, u64)> = addresses
        .iter()
        .filter_map(|address| {
            let text = match address {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            let value = match text.strip_prefix("0x") {
                Some(hex) => u64::from_str_radix(hex, 16),
                None => text.parse(),
            };
            Some((text, value.ok()?))
        })
        .collect();
    let values: Vec<u64> = addresses.iter().map(|(_, value)| *value).collect();
    let found = symbols.lookup(build_id, &values)?;
    let mut result = Map::new();
    for (text, value) in addresses {
        if let Some(symbol) = found.get(&value) {
            result.insert(text, serde_json::to_value(symbol)?);
        }
    }
    result.insert("type".into(), json!(kind));
    Ok(Some(result))
}
