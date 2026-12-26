use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;

use analyzer::{Symbols, stacktrace};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

/// Adds function names and source lines to Android crash stack traces.
#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Analyze a stack trace and print the result
    Analyze {
        /// File with the stack trace, or - for standard input
        file: PathBuf,
        /// Directory with the symbol files
        #[arg(long, default_value = "versions")]
        versions: PathBuf,
    },
    /// Look up addresses in one symbol file and print the result as JSON
    Lookup {
        /// A .so or .json symbol file
        file: PathBuf,
        /// Addresses in hexadecimal, for example 0x5de29c
        #[arg(required = true, value_parser = parse_address)]
        addresses: Vec<u64>,
    },
}

fn parse_address(text: &str) -> Result<u64, std::num::ParseIntError> {
    u64::from_str_radix(text.strip_prefix("0x").unwrap_or(text), 16)
}

fn main() -> Result<()> {
    let output = match Args::parse().command {
        Command::Analyze { file, versions } => {
            let input = if file.as_os_str() == "-" {
                let mut input = Vec::new();
                io::stdin().read_to_end(&mut input)?;
                input
            } else {
                fs::read(&file).with_context(|| format!("Cannot read {}", file.display()))?
            };
            let symbols = Symbols::open(versions)?;
            stacktrace::analyze(&String::from_utf8_lossy(&input), &symbols)
        }
        Command::Lookup { file, addresses } => {
            let mut symbols = Symbols::default();
            let Some(build_id) = symbols.add_file(&file)? else {
                bail!("{} has no build ID", file.display());
            };
            let found = symbols.lookup(&build_id, &addresses)?;
            let by_text: serde_json::Map<_, _> = found
                .iter()
                .map(|(address, symbol)| {
                    Ok((format!("0x{address:x}"), serde_json::to_value(symbol)?))
                })
                .collect::<Result<_>>()?;
            serde_json::to_string_pretty(&by_text)? + "\n"
        }
    };
    io::stdout().write_all(output.as_bytes())?;
    Ok(())
}
