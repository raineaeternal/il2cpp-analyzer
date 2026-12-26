//! Reads the search language, which is the one of Elasticsearch `query_string`
//! without ranges and regular expressions. See the README for examples.

use std::iter::Peekable;
use std::str::Chars;

use anyhow::{Result, bail, ensure};

/// The fields that are searched if the query does not name one.
pub const DEFAULT_FIELDS: Fields = &["backtrace", "header", "mods.name", "mods.version", "log"];

const MAX_DEPTH: usize = 50;

pub type Fields = &'static [&'static str];

fn fields(name: &str) -> Option<Fields> {
    Some(match name {
        "backtrace" => &["backtrace"],
        "header" => &["header"],
        "log" => &["log"],
        "mods" | "mods.*" => &["mods.name", "mods.version"],
        "mods.name" => &["mods.name"],
        "mods.version" => &["mods.version"],
        "userId" => &["userId"],
        "gameVersion" => &["gameVersion"],
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum Query {
    All,
    Exists(Fields),
    /// Any of the words in the text.
    Words(Fields, String),
    /// All words in this order, with up to `slop` other words between them.
    Phrase(Fields, String, u32),
    /// A regular expression made from a word with `*` or `?`.
    Pattern(Fields, String),
    /// A word with up to this many typos. `None` depends on the length.
    Fuzzy(Fields, String, Option<u8>),
    List(Vec<(Occur, Query)>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Occur {
    /// Without any `Must`, at least one of these has to match.
    Should,
    Must,
    MustNot,
}

pub fn parse(text: &str) -> Result<Query> {
    let mut parser = Parser {
        chars: text.chars().peekable(),
        depth: 0,
    };
    let query = parser.list(DEFAULT_FIELDS)?;
    ensure!(parser.chars.next().is_none(), "There is a ) without a (");
    Ok(query)
}

struct Parser<'a> {
    chars: Peekable<Chars<'a>>,
    depth: usize,
}

/// A word up to the next space or special character.
#[derive(Default)]
struct Word {
    text: String,
    /// The word as a regular expression.
    pattern: String,
    has_wildcard: bool,
    has_escape: bool,
}

impl Parser<'_> {
    /// Clauses up to the end or the next `)`.
    ///
    /// AND and OR work as in Elasticsearch, which has no operator precedence:
    /// AND makes the clauses on both sides required, and OR changes nothing.
    /// `a OR b AND c` therefore needs b and c, but not a.
    fn list(&mut self, fields: Fields) -> Result<Query> {
        let mut clauses: Vec<(Occur, Query)> = Vec::new();
        loop {
            self.skip_spaces();
            if matches!(self.chars.peek(), None | Some(')')) {
                break;
            }
            let operator = self.operator(&["AND", "&&", "OR", "||"]);
            let and = matches!(operator, Some("AND" | "&&"));
            if let Some(operator) = operator {
                ensure!(!clauses.is_empty(), "{operator} needs a word before it");
            }
            let mut occur = if and { Occur::Must } else { Occur::Should };
            let modifier = self.modifier();
            match modifier {
                Some("+") => occur = Occur::Must,
                Some(_) => occur = Occur::MustNot,
                None => {}
            }
            self.skip_spaces();
            if matches!(self.chars.peek(), None | Some(')')) {
                bail!(
                    "{} needs a word after it",
                    modifier.or(operator).unwrap_or_default()
                );
            }
            if and
                && let Some((previous, _)) = clauses.last_mut()
                && *previous == Occur::Should
            {
                *previous = Occur::Must;
            }
            clauses.push((occur, self.clause(fields)?));
        }
        Ok(match clauses.as_mut_slice() {
            [(Occur::Should | Occur::Must, _)] => clauses.remove(0).1,
            _ => Query::List(clauses),
        })
    }

    fn clause(&mut self, fields: Fields) -> Result<Query> {
        let query = match self.chars.peek() {
            Some('(') => {
                self.chars.next();
                self.depth += 1;
                ensure!(self.depth <= MAX_DEPTH, "There are too many ( in the query");
                let query = self.list(fields)?;
                self.depth -= 1;
                ensure!(self.chars.next() == Some(')'), "There is a ( without a )");
                ensure!(
                    query != Query::List(vec![]),
                    "There is nothing between ( and )"
                );
                query
            }
            Some('"') => {
                let text = self.quoted()?;
                let slop = self.suffix('~').and_then(|n| n.parse().ok()).unwrap_or(0);
                Query::Phrase(fields, text, slop)
            }
            _ => return self.word_or_field(fields),
        };
        self.suffix('^');
        Ok(query)
    }

    fn word_or_field(&mut self, fields: Fields) -> Result<Query> {
        let word = self.word()?;
        if self.chars.peek() == Some(&':') {
            self.chars.next();
            return self.field(&word.text);
        }
        let query = if let Some(typos) = self.suffix('~') {
            // Old queries can have a similarity from 0 to 1 here.
            let typos = typos.parse::<f32>().ok().filter(|n| *n == 0.0 || *n >= 1.0);
            Query::Fuzzy(fields, word.text, typos.map(|n| n.min(2.0) as u8))
        } else if !word.has_wildcard {
            Query::Words(fields, word.text)
        } else if word.text != "*" {
            Query::Pattern(fields, word.pattern)
        } else if fields == DEFAULT_FIELDS {
            Query::All
        } else {
            Query::Exists(fields)
        };
        // Boosts change the score, but the results are sorted by date.
        self.suffix('^');
        Ok(query)
    }

    /// The part after `name:`.
    fn field(&mut self, name: &str) -> Result<Query> {
        self.skip_spaces();
        if matches!(self.chars.peek(), None | Some(')')) {
            bail!("{name}: needs a word after it");
        }
        let unknown = |name: &str| {
            format!("There is no field {name}. Put quotes around text that contains a colon")
        };
        if name == "_exists_" {
            let name = match self.chars.peek() {
                Some('"') => self.quoted()?,
                _ => self.word()?.text,
            };
            let Some(fields) = fields(&name) else {
                bail!(unknown(&name));
            };
            return Ok(Query::Exists(fields));
        }
        let Some(fields) = fields(name) else {
            bail!(unknown(name));
        };
        self.clause(fields)
    }

    /// Reads a word. Stops at a `:` if the word can be the name of a field.
    fn word(&mut self) -> Result<Word> {
        let mut word = Word::default();
        while let Some(&c) = self.chars.peek() {
            match c {
                ':' if word.is_name() && !self.is_next("::") => break,
                '"' | '(' | ')' | '~' | '^' if !word.text.is_empty() => break,
                c if c.is_whitespace() => break,
                _ => {}
            }
            self.chars.next();
            match c {
                '\\' => {
                    let Some(escaped) = self.chars.next() else {
                        bail!("\\ needs a character after it");
                    };
                    word.has_escape = true;
                    word.push(escaped);
                }
                '*' | '?' => {
                    word.has_wildcard = true;
                    word.text.push(c);
                    word.pattern.push_str(if c == '*' { ".*" } else { "." });
                }
                // Not a field name, for example std::string.
                ':' if self.chars.peek() == Some(&':') => {
                    self.chars.next();
                    word.push(':');
                    word.push(':');
                }
                c => word.push(c),
            }
        }
        Ok(word)
    }

    fn quoted(&mut self) -> Result<String> {
        self.chars.next();
        let mut text = String::new();
        loop {
            match self.chars.next() {
                Some('"') => return Ok(text),
                Some('\\') => text.extend(self.chars.next()),
                Some(c) => text.push(c),
                None => bail!("There is a \" without a second \""),
            }
        }
    }

    /// The number after `~` or `^`, which can be empty.
    fn suffix(&mut self, marker: char) -> Option<String> {
        self.chars.next_if_eq(&marker)?;
        let mut number = String::new();
        while let Some(c) = self.chars.next_if(|c| c.is_ascii_digit() || *c == '.') {
            number.push(c);
        }
        Some(number)
    }

    /// Reads one of these operators, if it is a word of its own.
    fn operator(&mut self, operators: &[&'static str]) -> Option<&'static str> {
        let operator = *operators.iter().find(|operator| {
            let after = self.chars.clone().nth(operator.len());
            let is_word = operator.starts_with(char::is_alphabetic);
            self.is_next(operator)
                && (!is_word || after.is_none_or(|c| c.is_whitespace() || "()\"".contains(c)))
        })?;
        self.chars.nth(operator.len() - 1);
        self.skip_spaces();
        Some(operator)
    }

    fn modifier(&mut self) -> Option<&'static str> {
        self.operator(&["NOT", "!", "-", "+"])
    }

    fn is_next(&self, text: &str) -> bool {
        self.chars.clone().take(text.len()).eq(text.chars())
    }

    fn skip_spaces(&mut self) {
        while self.chars.next_if(|c| c.is_whitespace()).is_some() {}
    }
}

impl Word {
    fn push(&mut self, c: char) {
        self.text.push(c);
        // The words in the index are in lower case.
        for c in c.to_lowercase() {
            if c.is_ascii_punctuation() {
                self.pattern.push('\\');
            }
            self.pattern.push(c);
        }
    }

    fn is_name(&self) -> bool {
        !self.has_escape
            && self
                .text
                .starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && self
                .text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.*".contains(c))
    }
}
