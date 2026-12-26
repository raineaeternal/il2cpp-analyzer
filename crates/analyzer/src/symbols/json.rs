//! Lookups in JSON function lists:
//! `{"buildID": "..", "functions": [{"name", "sig", "ranges": [["0x..", "0x.."]]}]}`
//!
//! The lists are up to 70 MB. A lookup goes through the functions one by one and
//! keeps only the matches, so it needs almost no memory of its own.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result};
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

use super::{Symbol, map_file};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Function {
    pub name: String,
    pub sig: String,
    /// First and last address of each part, as hexadecimal text.
    pub ranges: Vec<(String, String)>,
}

impl Function {
    /// The lowest address of the function.
    pub fn start(&self) -> Option<u64> {
        self.ranges.iter().filter_map(|r| parse_hex(&r.0)).min()
    }
}

/// A function as it is in the file, without copying its text.
#[derive(Deserialize)]
struct RawFunction<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(borrow)]
    sig: Cow<'a, str>,
    #[serde(borrow)]
    ranges: Vec<(&'a str, &'a str)>,
}

fn parse_hex(text: &str) -> Option<u64> {
    u64::from_str_radix(text.strip_prefix("0x")?, 16).ok()
}

/// Reads the build ID. The whole file is only read if it is not the first field.
pub fn read_build_id(path: &Path) -> Result<Option<String>> {
    const PREFIX: &str = "{\"buildID\":\"";
    let mut start = Vec::new();
    File::open(path)?.take(128).read_to_end(&mut start)?;
    if start.is_empty() {
        return Ok(None);
    }
    let id = String::from_utf8_lossy(&start)
        .strip_prefix(PREFIX)
        .and_then(|rest| rest.split_once('"'))
        .map(|(id, _)| id.to_owned());
    if let Some(id) = id {
        return Ok(Some(id.to_ascii_lowercase()));
    }

    #[derive(Deserialize)]
    struct Header {
        #[serde(rename = "buildID")]
        build_id: Option<String>,
    }
    let Some(data) = map_file(path)? else {
        return Ok(None);
    };
    let header: Header = serde_json::from_slice(&data).context("Invalid JSON")?;
    Ok(header.build_id.map(|id| id.to_ascii_lowercase()))
}

pub fn lookup(data: &[u8], addresses: &[u64]) -> Result<BTreeMap<u64, Symbol>> {
    let mut search = Search {
        addresses: addresses.to_vec(),
        found: BTreeMap::new(),
    };
    search.addresses.sort_unstable();
    search.addresses.dedup();
    let mut json = serde_json::Deserializer::from_slice(data);
    (&mut json)
        .deserialize_map(FileVisitor(&mut search))
        .context("Invalid JSON")?;
    Ok(search.found)
}

struct Search {
    /// Sorted. Found addresses are removed, so the first match is used.
    addresses: Vec<u64>,
    found: BTreeMap<u64, Symbol>,
}

impl Search {
    fn check(&mut self, function: &RawFunction) {
        for (start, end) in &function.ranges {
            let (Some(start), Some(end)) = (parse_hex(start), parse_hex(end)) else {
                continue;
            };
            let from = self.addresses.partition_point(|&a| a < start);
            let to = self.addresses.partition_point(|&a| a <= end);
            if from >= to {
                continue;
            }
            for address in self.addresses.drain(from..to) {
                let function = Function {
                    name: function.name.to_string(),
                    sig: function.sig.to_string(),
                    ranges: function
                        .ranges
                        .iter()
                        .map(|(s, e)| (s.to_string(), e.to_string()))
                        .collect(),
                };
                self.found.insert(address, Symbol::Function(function));
            }
        }
    }
}

struct FileVisitor<'s>(&'s mut Search);

impl<'de> Visitor<'de> for FileVisitor<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a symbol file")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<Cow<str>>()? {
            if key == "functions" {
                map.next_value_seed(FunctionList(self.0))?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

struct FunctionList<'s>(&'s mut Search);

impl<'de> DeserializeSeed<'de> for FunctionList<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for FunctionList<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a list of functions")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(function) = seq.next_element::<RawFunction>()? {
            self.0.check(&function);
        }
        Ok(())
    }
}
