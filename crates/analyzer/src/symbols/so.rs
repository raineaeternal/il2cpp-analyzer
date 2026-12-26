//! Lookups in `.so` libraries with DWARF debug info.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

use addr2line::Loader;
use anyhow::{Result, anyhow};
use object::{Object, ObjectSection};
use serde::Serialize;

use super::Symbol;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SourceLine {
    pub file: String,
    pub line: u32,
    pub column: u32,
}

/// Reads the build ID, and whether the library has debug info.
pub fn read_build_id(data: &[u8]) -> Result<Option<(String, bool)>> {
    let elf = object::File::parse(data)?;
    let has_debug_info = elf
        .section_by_name(".debug_info")
        .is_some_and(|section| section.size() > 0);
    let id = elf.build_id()?.map(|bytes| {
        bytes.iter().fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
    });
    Ok(id.map(|id| (id, has_debug_info)))
}

pub fn lookup(path: &Path, addresses: &[u64]) -> Result<BTreeMap<u64, Symbol>> {
    // The error of addr2line is not Send + Sync, so only its text is kept.
    let loader = Loader::new(path).map_err(|e| anyhow!("{e}"))?;
    let mut found = BTreeMap::new();
    for &address in addresses {
        // addr2line adds 1 to the address, which overflows for this one.
        if address == u64::MAX {
            continue;
        }
        let lines = source_lines(&loader, address).map_err(|e| anyhow!("0x{address:x}: {e}"))?;
        if !lines.is_empty() {
            found.insert(address, Symbol::Lines(lines));
        }
    }
    Ok(found)
}

fn source_lines(
    loader: &Loader,
    address: u64,
) -> Result<Vec<SourceLine>, Box<dyn std::error::Error>> {
    let mut lines = Vec::new();
    let mut frames = loader.find_frames(address)?;
    while let Some(frame) = frames.next()? {
        if let Some(location) = frame.location
            && let Some(file) = location.file
        {
            lines.push(SourceLine {
                file: file.to_owned(),
                line: location.line.unwrap_or(0),
                column: location.column.unwrap_or(0),
            });
        }
    }
    Ok(lines)
}
