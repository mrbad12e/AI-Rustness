//! A tiny Markdown-to-blocks parser for the transcript.
//!
//! The output is width-independent: blocks hold styled spans and are wrapped by
//! the renderer for whatever terminal width is current. That means resizing
//! reflows correctly and code/tables never depend on a previous frame.

mod block;
mod parse;
mod style;

pub use block::{Align, Block};
pub use parse::{parse, plain, preformatted};
pub use style::{Span, Style};

#[cfg(test)]
#[path = "../test/markdown.rs"]
mod tests;
