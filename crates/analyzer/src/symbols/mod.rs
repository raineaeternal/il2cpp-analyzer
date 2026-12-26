//! Finds the symbol file for a build ID and looks addresses up in it.
//!
//! There are two kinds of symbol file: `.so` libraries with DWARF debug info,
//! and `.json` function lists exported from Ghidra (libil2cpp and libunity).

mod json;
mod so;

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use memmap2::Mmap;
use serde::Serialize;

pub use json::Function;
pub use so::SourceLine;

/// JSON files in a directory with this name are named after the game version.
const BEAT_SABER_DIR: &str = "com.beatgames.beatsaber";

/// What a symbol file knows about one address.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Symbol {
    /// The function around the address, from a JSON file.
    Function(Function),
    /// The source lines, innermost inlined function first, from a `.so`.
    Lines(Vec<SourceLine>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Json,
    So { has_debug_info: bool },
}

#[derive(Debug, Clone)]
struct SymbolFile {
    path: PathBuf,
    kind: Kind,
}

/// All known symbol files, by build ID.
#[derive(Debug, Clone, Default)]
pub struct Symbols {
    root: PathBuf,
    files: HashMap<String, SymbolFile>,
}

impl Symbols {
    /// Finds all symbol files in `root` and its subdirectories. Files that
    /// cannot be read are reported and skipped.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        let mut symbols = Self {
            root: root.clone(),
            files: HashMap::new(),
        };
        symbols.add_dir(&root)?;
        Ok(symbols)
    }

    fn add_dir(&mut self, dir: &Path) -> Result<()> {
        let mut entries = fs::read_dir(dir)
            .and_then(|entries| entries.collect::<Result<Vec<_>, _>>())
            .with_context(|| format!("Cannot read {}", dir.display()))?;
        // The order decides which of two files with the same build ID is used.
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                self.add_dir(&path)?;
            } else if let Err(e) = self.add_file(&path) {
                eprintln!("Skipped {}: {e:#}", path.display());
            }
        }
        Ok(())
    }

    /// Adds one symbol file and returns its build ID. Returns `None` for files
    /// without one, and for the empty files that mark a missing download.
    pub fn add_file(&mut self, path: &Path) -> Result<Option<String>> {
        let kind_and_id = match path.extension().and_then(|e| e.to_str()) {
            Some("json") => json::read_build_id(path)?.map(|id| (Kind::Json, id)),
            Some("so") => match map_file(path)? {
                Some(data) => so::read_build_id(&data)?
                    .map(|(id, has_debug_info)| (Kind::So { has_debug_info }, id)),
                None => None,
            },
            _ => None,
        };
        let Some((kind, build_id)) = kind_and_id else {
            return Ok(None);
        };
        // A stripped library must not hide one that has debug info.
        let useless = Kind::So {
            has_debug_info: false,
        };
        if kind != useless || !self.contains(&build_id) {
            let path = path.to_owned();
            self.files
                .insert(build_id.clone(), SymbolFile { path, kind });
        }
        Ok(Some(build_id))
    }

    pub fn contains(&self, build_id: &str) -> bool {
        self.kind(build_id).is_some()
    }

    /// The kind of the symbol file with this build ID.
    pub fn kind(&self, build_id: &str) -> Option<Kind> {
        let file = self.files.get(&build_id.to_ascii_lowercase())?;
        Some(file.kind)
    }

    /// The path of each symbol file, relative to the root and without extension.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = self
            .files
            .values()
            .map(|file| {
                let path = file.path.strip_prefix(&self.root).unwrap_or(&file.path);
                path.with_extension("").to_string_lossy().into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// Looks up addresses in the symbol file with this build ID. Addresses that
    /// are not found are missing from the result. An unknown build ID gives an
    /// empty result.
    pub fn lookup(&self, build_id: &str, addresses: &[u64]) -> Result<BTreeMap<u64, Symbol>> {
        let Some(file) = self.files.get(&build_id.to_ascii_lowercase()) else {
            return Ok(BTreeMap::new());
        };
        match file.kind {
            Kind::Json => {
                let Some(data) = map_file(&file.path)? else {
                    return Ok(BTreeMap::new());
                };
                json::lookup(&data, addresses)
            }
            Kind::So {
                has_debug_info: true,
            } => so::lookup(&file.path, addresses),
            Kind::So {
                has_debug_info: false,
            } => Ok(BTreeMap::new()),
        }
        .with_context(|| format!("Lookup in {} failed", file.path.display()))
    }

    /// Beat Saber versions with a symbol file, as (version, build ID).
    pub fn beat_saber_versions(&self) -> BTreeMap<String, String> {
        self.files
            .iter()
            .filter(|(_, file)| file.kind == Kind::Json)
            .filter(|(_, file)| file.path.iter().any(|part| part == BEAT_SABER_DIR))
            .filter_map(|(id, file)| {
                let version = file.path.file_stem()?.to_string_lossy().into_owned();
                Some((version, id.clone()))
            })
            .collect()
    }

    /// The Beat Saber version whose libil2cpp has this build ID.
    pub fn beat_saber_version(&self, build_id: &str) -> Option<String> {
        let file = self.files.get(&build_id.to_ascii_lowercase())?;
        let is_beat_saber = file.path.iter().any(|part| part == BEAT_SABER_DIR);
        if file.kind != Kind::Json || !is_beat_saber {
            return None;
        }
        Some(file.path.file_stem()?.to_string_lossy().into_owned())
    }
}

/// Reads the build ID of a `.so` library with any file name, and whether it has
/// debug info.
pub fn read_so(path: &Path) -> Result<Option<(String, bool)>> {
    match map_file(path)? {
        Some(data) => so::read_build_id(&data),
        None => anyhow::bail!("{} is empty", path.display()),
    }
}

/// Maps a file into memory, so only the parts that are used are read. Returns
/// `None` for an empty file.
fn map_file(path: &Path) -> Result<Option<Mmap>> {
    let file = File::open(path)?;
    if file.metadata()?.len() == 0 {
        return Ok(None);
    }
    // SAFETY: symbol files are never changed in place. New ones are written to
    // a temporary file and then moved here.
    Ok(Some(unsafe { Mmap::map(&file)? }))
}
