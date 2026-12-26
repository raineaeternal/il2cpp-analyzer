//! Adds function names and source lines to Android crash stack traces.
//!
//! This crate knows nothing about the database, the web server or downloads. It
//! only needs a directory with symbol files (see [`Symbols`]).

pub mod stacktrace;
pub mod symbols;

pub use symbols::Symbols;
