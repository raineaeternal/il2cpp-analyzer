//! Reads Android crash stack traces and adds what the symbol files know.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::{Result, bail};
use regex::Regex;

use crate::symbols::{Symbol, Symbols};

/// A backtrace line, for example
/// `#01 pc 00000000005de29c  /data/app/libunity.so (func+232) (BuildId: 7f44..)`
static FRAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"#[0-9]+? +?pc +?(?<address>.{16}) +?/.+?(?<paren>\()",
        r".*?(?<build>BuildId: )(?<build_id>[0-9a-fA-F]+)\)",
    ))
    .expect("valid regex")
});

struct Frame<'a> {
    address: u64,
    build_id: &'a str,
    /// Position of the first parenthesis after the library path.
    paren: usize,
    /// Position of `BuildId: `.
    build: usize,
    end: usize,
}

fn frames(stacktrace: &str) -> impl Iterator<Item = Frame<'_>> {
    FRAME.captures_iter(stacktrace).filter_map(|captures| {
        Some(Frame {
            address: u64::from_str_radix(&captures["address"], 16).ok()?,
            build_id: captures.name("build_id")?.as_str(),
            paren: captures.name("paren")?.start(),
            build: captures.name("build")?.start(),
            end: captures.get(0)?.end(),
        })
    })
}

/// The addresses in a stack trace, by build ID.
pub fn addresses(stacktrace: &str) -> BTreeMap<String, Vec<u64>> {
    let mut result: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for frame in frames(stacktrace) {
        let addresses = result.entry(frame.build_id.to_owned()).or_default();
        if !addresses.contains(&frame.address) {
            addresses.push(frame.address);
        }
    }
    result
}

/// Adds function names and source lines to the frames of a stack trace.
///
/// Function names go in front of the build ID. Source lines go on new lines
/// below the frame. If a symbol file cannot be read, its frames stay as they are.
pub fn analyze(stacktrace: &str, symbols: &Symbols) -> String {
    let mut found = BTreeMap::new();
    for (build_id, addresses) in addresses(stacktrace) {
        match symbols.lookup(&build_id, &addresses) {
            Ok(result) => {
                found.insert(build_id, result);
            }
            Err(e) => eprintln!("{e:#}"),
        }
    }

    let mut output = String::with_capacity(stacktrace.len() + 1);
    // Everything before this position is in the output.
    let mut copied = 0;
    for frame in frames(stacktrace) {
        let symbol = found
            .get(frame.build_id)
            .and_then(|symbols| symbols.get(&frame.address));
        match symbol {
            Some(Symbol::Function(function)) => {
                let offset = frame.address - function.start().unwrap_or(frame.address);
                // In front of the parenthesis around the build ID.
                let position = frame.build - 1;
                output.push_str(&stacktrace[copied..position]);
                output.push_str(&format!("({}+{offset}) ", function.sig));
                copied = position;
            }
            Some(Symbol::Lines(lines)) => {
                let line_start = stacktrace[..frame.paren].rfind('\n').map_or(0, |i| i + 1);
                let indent = stacktrace[line_start..frame.paren].chars().count();
                let line_end = stacktrace[frame.end..]
                    .find('\n')
                    .map_or(stacktrace.len(), |i| frame.end + i);
                output.push_str(&stacktrace[copied..line_end]);
                for line in lines {
                    output.push_str(&format!(
                        "\n{:indent$}{}:{}:{}",
                        "", line.file, line.line, line.column
                    ));
                }
                copied = line_end;
            }
            None => {}
        }
    }
    output.push_str(&stacktrace[copied..]);
    if !output.ends_with('\n') {
        output.push('\n');
    }
    output
}

/// The Beat Saber version whose libil2cpp is in the stack trace.
pub fn beat_saber_version(stacktrace: &str, symbols: &Symbols) -> Option<String> {
    frames(stacktrace).find_map(|frame| symbols.beat_saber_version(frame.build_id))
}

/// The parts of a stack trace.
#[derive(Debug, Clone, PartialEq)]
pub struct Sections {
    pub header: String,
    pub registers: String,
    pub backtrace: Option<String>,
    pub stack: Option<String>,
}

/// Splits a stack trace into its parts. Fails if it has no header or registers.
/// Leaves out the other threads that CrashReporter adds to a full crash report,
/// so a search in the backtrace finds only the thread that crashed.
pub fn split(stacktrace: &str) -> Result<Sections> {
    const BACKTRACE: &str = "\n\nbacktrace:\n";
    const STACK: &str = "\nstack:\n";
    // Takes the place of the backtrace, usually after a BUS_ADRALN.
    const FAILED_TO_UNWIND: &str = "\nFailed to unwind\n";
    const OTHER_THREADS: &str = "\n--- Other thread stacktraces ---\n";
    // The registers of a normal crash are much shorter than this.
    const MAX_REGISTERS: usize = 800;

    let mut text = stacktrace.replace("\r\n", "\n");
    if let Some(end) = text.find(OTHER_THREADS) {
        text.truncate(end);
    }
    let backtrace_at = text.find(BACKTRACE);
    let stack_at = text.find(STACK);
    let unwind_at = text.find(FAILED_TO_UNWIND);

    let Some(header_at) = text.find("\nVersion '").map(|i| i + 1) else {
        bail!("Header not found, something is wrong with the stacktrace");
    };
    let Some(header_end) = text[header_at..].find("\n    x0").map(|i| header_at + i) else {
        bail!("Registers not found, something is wrong with the stacktrace");
    };
    let header = text[header_at..header_end].to_owned();

    // The first register, without the line break and indentation before it.
    let registers = &text[header_end + 5..];
    let registers_end = match (backtrace_at, unwind_at, stack_at) {
        (Some(end), _, _) | (None, Some(end), _) => Some(end),
        (None, None, None) => Some(text.len()),
        (None, None, Some(_)) => None,
    };
    let registers = registers_end
        .and_then(|end| registers.get(..end.checked_sub(header_end + 5)?))
        .filter(|registers| !registers.is_empty());
    let Some(registers) = registers else {
        bail!("Registers not found, something is wrong with the stacktrace");
    };
    let registers = if backtrace_at.is_some() {
        registers.replace("    ", "")
    } else {
        registers.to_owned()
    };
    if registers.len() > MAX_REGISTERS {
        bail!("Something is wrong with the stacktrace, length of registers is too long");
    }

    let backtrace = backtrace_at.map(|start| {
        let rest = &text[start + BACKTRACE.len()..];
        let end = stack_at.and_then(|end| end.checked_sub(start + BACKTRACE.len()));
        rest[..end.unwrap_or(rest.len())].replace("      ", "")
    });
    let stack = stack_at
        .map(|start| start + STACK.len())
        .or(unwind_at.map(|start| start + FAILED_TO_UNWIND.len()))
        .map(|start| text[start..].to_owned());

    Ok(Sections {
        header,
        registers,
        backtrace,
        stack,
    })
}
