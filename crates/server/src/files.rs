//! The directory with the symbol files.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use analyzer::Symbols;
use anyhow::{Context, Result};
use tempfile::NamedTempFile;

pub struct SymbolFiles {
    root: PathBuf,
    symbols: RwLock<Arc<Symbols>>,
}

impl SymbolFiles {
    pub fn open(root: &Path) -> Result<Self> {
        Ok(Self {
            root: root.to_owned(),
            symbols: RwLock::new(Arc::new(Symbols::open(root)?)),
        })
    }

    /// The symbol files at this moment. Files that are added later do not
    /// change it, so an analysis never blocks a download.
    pub fn symbols(&self) -> Arc<Symbols> {
        let symbols = self.symbols.read();
        symbols.unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Whether this file exists. An empty file marks a missing download.
    pub fn exists(&self, path: &Path) -> bool {
        self.root.join(path).exists()
    }

    /// A temporary file for `store`.
    pub fn temporary(&self) -> Result<NamedTempFile> {
        // On the same file system as its final place, so it can be moved there.
        tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o644))
            .tempfile_in(&self.root)
            .with_context(|| format!("Cannot write to {}", self.root.display()))
    }

    /// Moves a complete file to its place, for example `uploaded/<id>.so`, and
    /// uses it from now on.
    pub fn store(&self, file: NamedTempFile, path: &Path) -> Result<()> {
        let path = self.root.join(path);
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory)?;
        }
        file.persist(&path)
            .with_context(|| format!("Cannot write {}", path.display()))?;
        let mut symbols = self.symbols.write().unwrap_or_else(PoisonError::into_inner);
        Arc::make_mut(&mut symbols)
            .add_file(&path)
            .with_context(|| format!("Cannot read {}", path.display()))?;
        Ok(())
    }
}
