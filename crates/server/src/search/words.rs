//! Splits text into words by the rules of Unicode, as Elasticsearch does.
//! `libcustom-types.so` becomes `libcustom` and `types.so`.

use tantivy::tokenizer::{Token, TokenStream, Tokenizer};
use unicode_segmentation::{UnicodeSegmentation, UnicodeWordIndices};

/// Longer words are cut into pieces.
const MAX_CHARS: usize = 255;

#[derive(Clone, Default)]
pub struct Words;

pub struct WordStream<'a> {
    words: UnicodeWordIndices<'a>,
    /// What is left of a long word, with its position in the text.
    rest: (usize, &'a str),
    token: Token,
}

impl Tokenizer for Words {
    type TokenStream<'a> = WordStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> WordStream<'a> {
        WordStream {
            words: text.unicode_word_indices(),
            rest: (0, ""),
            token: Token::default(),
        }
    }
}

impl TokenStream for WordStream<'_> {
    fn advance(&mut self) -> bool {
        if self.rest.1.is_empty() {
            match self.words.next() {
                Some(word) => self.rest = word,
                None => return false,
            }
        }
        let (start, word) = self.rest;
        let length = word
            .char_indices()
            .nth(MAX_CHARS)
            .map_or(word.len(), |(i, _)| i);
        self.rest = (start + length, &word[length..]);
        self.token.offset_from = start;
        self.token.offset_to = start + length;
        self.token.position = self.token.position.wrapping_add(1);
        self.token.text.clear();
        self.token.text.push_str(&word[..length]);
        true
    }

    fn token(&self) -> &Token {
        &self.token
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.token
    }
}
