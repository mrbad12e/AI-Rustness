//! A tiny Markdown-to-blocks parser for the transcript.
//!
//! The output is width-independent: blocks hold styled spans and are wrapped by
//! the renderer for whatever terminal width is current. That means resizing
//! reflows correctly and code/tables never depend on a previous frame.

use crossterm::style::Color;
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub fg: Option<Color>,
    pub bg: Option<Color>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub crossed: bool,
    pub dim: bool,
}

impl Style {
    pub fn fg(color: Color) -> Self {
        Self {
            fg: Some(color),
            ..Self::default()
        }
    }

    pub fn merge(self, other: Self) -> Self {
        Self {
            fg: other.fg.or(self.fg),
            bg: other.bg.or(self.bg),
            bold: self.bold || other.bold,
            italic: self.italic || other.italic,
            underline: self.underline || other.underline,
            crossed: self.crossed || other.crossed,
            dim: self.dim || other.dim,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
}

impl Span {
    pub fn new(text: impl Into<String>, style: Style) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Paragraph(Vec<Span>),
    Heading {
        level: u8,
        spans: Vec<Span>,
    },
    Preformatted {
        lines: Vec<String>,
    },
    Code {
        language: Option<String>,
        lines: Vec<String>,
    },
    Quote(Vec<Span>),
    ListItem {
        marker: String,
        depth: usize,
        spans: Vec<Span>,
    },
    Table {
        aligns: Vec<Align>,
        header: Vec<Vec<Span>>,
        rows: Vec<Vec<Vec<Span>>>,
    },
    Rule,
}

/// Parses model output as GitHub-flavoured Markdown.
pub fn parse(markdown: &str) -> Vec<Block> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM;
    let mut builder = Builder::default();
    for event in Parser::new_ext(markdown, options) {
        builder.event(event);
    }
    builder.finish()
}

/// Plain text that still honours source newlines but has no Markdown syntax.
pub fn plain(text: &str) -> Vec<Block> {
    vec![Block::Paragraph(vec![Span::new(text, Style::default())])]
}

/// Content whose spacing should be preserved, such as tool output.
pub fn preformatted(text: &str) -> Vec<Block> {
    vec![Block::Preformatted {
        lines: split_lines(text),
    }]
}

fn split_lines(text: &str) -> Vec<String> {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(str::to_string)
        .collect()
}

#[derive(Default)]
struct Builder {
    blocks: Vec<Block>,
    inline: Vec<Span>,
    inline_styles: Vec<InlineStyle>,
    heading: Option<u8>,
    quote_depth: usize,
    lists: Vec<ListState>,
    item: Option<ItemState>,
    code: Option<CodeState>,
    table: Option<TableState>,
}

#[derive(Debug, Clone)]
enum InlineStyle {
    Emphasis,
    Strong,
    Strikethrough,
    Link { dest: String, text_start: usize },
    Image,
}

impl InlineStyle {
    fn style(&self) -> Style {
        match self {
            InlineStyle::Emphasis => Style {
                italic: true,
                ..Style::default()
            },
            InlineStyle::Strong => Style {
                bold: true,
                ..Style::default()
            },
            InlineStyle::Strikethrough => Style {
                crossed: true,
                ..Style::default()
            },
            InlineStyle::Link { .. } => Style {
                fg: Some(Color::Blue),
                underline: true,
                ..Style::default()
            },
            InlineStyle::Image => Style {
                italic: true,
                ..Style::default()
            },
        }
    }
}

struct ListState {
    next: u64,
    ordered: bool,
}

struct ItemState {
    marker: String,
    depth: usize,
    first_flushed: bool,
}

struct CodeState {
    language: Option<String>,
    text: String,
}

#[derive(Default)]
struct TableState {
    aligns: Vec<Align>,
    header: Vec<Vec<Span>>,
    rows: Vec<Vec<Vec<Span>>>,
    in_head: bool,
    row: Vec<Vec<Span>>,
}

impl Builder {
    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.text(text.as_ref()),
            Event::Code(code) => self.push_span(code.as_ref(), inline_code_style()),
            Event::SoftBreak => self.push_span(" ", Style::default()),
            Event::HardBreak => self.push_span("\n", Style::default()),
            Event::Rule => {
                self.flush_paragraph();
                self.blocks.push(Block::Rule);
            }
            Event::TaskListMarker(checked) => {
                let marker = if checked { "[x] " } else { "[ ] " };
                self.push_span(
                    marker,
                    Style {
                        bold: true,
                        ..Style::default()
                    },
                );
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                self.push_span(html.as_ref(), dim_style());
            }
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                self.push_span(math.as_ref(), inline_code_style());
            }
            Event::FootnoteReference(label) => {
                self.push_span(&format!("[^{}]", label), Style::fg(Color::Blue));
            }
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => self.flush_paragraph(),
            Tag::Heading { level, .. } => {
                self.flush_paragraph();
                self.heading = Some(heading_level(level));
            }
            Tag::BlockQuote(_) => {
                self.flush_paragraph();
                self.quote_depth += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush_paragraph();
                let language = match kind {
                    CodeBlockKind::Fenced(language) if !language.is_empty() => {
                        Some(language.to_string())
                    }
                    _ => None,
                };
                self.code = Some(CodeState {
                    language,
                    text: String::new(),
                });
            }
            Tag::List(start) => {
                self.flush_paragraph();
                self.lists.push(ListState {
                    next: start.unwrap_or(1),
                    ordered: start.is_some(),
                });
            }
            Tag::Item => {
                self.flush_paragraph();
                let depth = self.lists.len().saturating_sub(1);
                let marker = if let Some(list) = self.lists.last_mut() {
                    if list.ordered {
                        let marker = format!("{}. ", list.next);
                        list.next += 1;
                        marker
                    } else {
                        "• ".to_string()
                    }
                } else {
                    "• ".to_string()
                };
                self.item = Some(ItemState {
                    marker,
                    depth,
                    first_flushed: false,
                });
            }
            Tag::Table(aligns) => {
                self.flush_paragraph();
                self.table = Some(TableState {
                    aligns: aligns.iter().copied().map(align).collect(),
                    ..TableState::default()
                });
            }
            Tag::TableHead => {
                if let Some(table) = &mut self.table {
                    table.in_head = true;
                }
            }
            Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.row.clear();
                }
            }
            Tag::TableCell => self.inline.clear(),
            Tag::Emphasis => self.inline_styles.push(InlineStyle::Emphasis),
            Tag::Strong => self.inline_styles.push(InlineStyle::Strong),
            Tag::Strikethrough => self.inline_styles.push(InlineStyle::Strikethrough),
            Tag::Link { dest_url, .. } => self.inline_styles.push(InlineStyle::Link {
                dest: dest_url.to_string(),
                text_start: self.inline.len(),
            }),
            Tag::Image { .. } => self.inline_styles.push(InlineStyle::Image),
            Tag::HtmlBlock
            | Tag::FootnoteDefinition(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Superscript
            | Tag::Subscript
            | Tag::MetadataBlock(_) => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.flush_paragraph(),
            TagEnd::Heading(_) => {
                self.flush_paragraph();
                self.heading = None;
            }
            TagEnd::BlockQuote(_) => {
                self.flush_paragraph();
                self.quote_depth = self.quote_depth.saturating_sub(1);
            }
            TagEnd::CodeBlock => self.flush_code(),
            TagEnd::List(_) => {
                self.flush_paragraph();
                self.lists.pop();
            }
            TagEnd::Item => {
                self.flush_paragraph();
                self.item = None;
            }
            TagEnd::Table => self.flush_table(),
            TagEnd::TableHead => {
                if let Some(table) = &mut self.table {
                    table.in_head = false;
                    // `TableHead` may contain cells directly, or a `TableRow`
                    // depending on how the events are grouped.
                    if table.header.is_empty() && !table.row.is_empty() {
                        table.header = std::mem::take(&mut table.row);
                    }
                    table.row.clear();
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.row);
                    if table.in_head {
                        table.header = row;
                    } else {
                        table.rows.push(row);
                    }
                }
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inline);
                if let Some(table) = &mut self.table {
                    table.row.push(cell);
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.inline_styles.pop();
            }
            TagEnd::Link => {
                if let Some(InlineStyle::Link { dest, text_start }) = self.inline_styles.pop() {
                    let text: String = self.inline[text_start..]
                        .iter()
                        .map(|span| span.text.as_str())
                        .collect();
                    let text = text.trim();
                    if !dest.is_empty() && text != dest {
                        self.push_span(&format!(" ({})", dest), dim_style());
                    }
                }
            }
            TagEnd::Image => {
                self.inline_styles.pop();
            }
            TagEnd::HtmlBlock
            | TagEnd::FootnoteDefinition
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::MetadataBlock(_) => {}
        }
    }

    fn text(&mut self, text: &str) {
        if let Some(code) = &mut self.code {
            code.text.push_str(text);
            return;
        }
        let style = self.current_style();
        self.push_span(text, style);
    }

    fn push_span(&mut self, text: &str, style: Style) {
        if text.is_empty() {
            return;
        }
        if let Some(last) = self.inline.last_mut()
            && last.style == style
        {
            last.text.push_str(text);
            return;
        }
        self.inline.push(Span::new(text, style));
    }

    fn current_style(&self) -> Style {
        let mut style = if let Some(level) = self.heading {
            heading_style(level)
        } else if self.quote_depth > 0 {
            Style {
                fg: Some(Color::DarkGrey),
                italic: true,
                ..Style::default()
            }
        } else {
            Style::default()
        };

        for inline in &self.inline_styles {
            style = style.merge(inline.style());
        }
        style
    }

    fn flush_paragraph(&mut self) {
        if self.inline.is_empty() {
            return;
        }
        let spans = std::mem::take(&mut self.inline);

        if let Some(level) = self.heading {
            self.blocks.push(Block::Heading { level, spans });
            return;
        }

        if let Some(item) = &mut self.item {
            let marker = if item.first_flushed {
                String::new()
            } else {
                item.marker.clone()
            };
            item.first_flushed = true;
            self.blocks.push(Block::ListItem {
                marker,
                depth: item.depth,
                spans,
            });
            return;
        }

        if self.quote_depth > 0 {
            self.blocks.push(Block::Quote(spans));
        } else {
            self.blocks.push(Block::Paragraph(spans));
        }
    }

    fn flush_code(&mut self) {
        let Some(code) = self.code.take() else {
            return;
        };
        let mut lines = split_lines(&code.text);
        if lines.last().is_some_and(|line| line.is_empty()) {
            lines.pop();
        }
        self.blocks.push(Block::Code {
            language: code.language,
            lines,
        });
    }

    fn flush_table(&mut self) {
        if let Some(table) = self.table.take() {
            self.blocks.push(Block::Table {
                aligns: table.aligns,
                header: table.header,
                rows: table.rows,
            });
        }
    }

    fn finish(mut self) -> Vec<Block> {
        self.flush_paragraph();
        self.blocks
    }
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

pub fn heading_style(level: u8) -> Style {
    match level {
        1 => Style {
            fg: Some(Color::Cyan),
            bold: true,
            ..Style::default()
        },
        2 => Style {
            fg: Some(Color::Blue),
            bold: true,
            ..Style::default()
        },
        _ => Style {
            bold: true,
            ..Style::default()
        },
    }
}

fn inline_code_style() -> Style {
    Style {
        fg: Some(Color::Yellow),
        bg: Some(Color::DarkGrey),
        ..Style::default()
    }
}

fn dim_style() -> Style {
    Style {
        fg: Some(Color::DarkGrey),
        ..Style::default()
    }
}

fn align(alignment: Alignment) -> Align {
    match alignment {
        Alignment::Center => Align::Center,
        Alignment::Right => Align::Right,
        Alignment::None | Alignment::Left => Align::Left,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_headings_emphasis_and_lists() {
        let blocks = parse("# Title\n\n**bold** and *italic*\n\n- one\n- two");
        assert!(matches!(blocks[0], Block::Heading { level: 1, .. }));
        assert!(
            blocks
                .iter()
                .any(|block| matches!(block, Block::Paragraph(spans)
            if spans.iter().any(|span| span.text.contains("bold") && span.style.bold)))
        );
        let items = blocks
            .iter()
            .filter(|block| matches!(block, Block::ListItem { .. }))
            .count();
        assert_eq!(items, 2);
    }

    #[test]
    fn parses_tables_with_alignments() {
        let blocks = parse("| a | b |\n|:-|--:|\n| 1 | 2 |");
        let Block::Table {
            aligns,
            header,
            rows,
        } = &blocks[0]
        else {
            panic!("expected a table");
        };
        assert_eq!(aligns, &[Align::Left, Align::Right]);
        assert_eq!(header.len(), 2);
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn parses_fenced_code_without_inline_markdown() {
        let blocks = parse("```rust\nlet x = *y*;\n```");
        let Block::Code { language, lines } = &blocks[0] else {
            panic!("expected code");
        };
        assert_eq!(language.as_deref(), Some("rust"));
        assert_eq!(lines, &["let x = *y*;"]);
    }
}
