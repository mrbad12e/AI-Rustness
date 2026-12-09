//! The pulldown-cmark event machine that assembles [`Block`]s.

use crossterm::style::Color;
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use super::block::{Align, Block, split_lines};
use super::style::{InlineStyle, Span, Style, concat_text};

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

impl Builder {
    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.text(text.as_ref()),
            Event::Code(code) => self.push_span(code.as_ref(), Style::code()),
            Event::SoftBreak => self.push_span(" ", Style::default()),
            Event::HardBreak => self.push_span("\n", Style::default()),
            Event::Rule => {
                self.flush_paragraph();
                self.blocks.push(Block::Rule);
            }
            Event::TaskListMarker(checked) => {
                self.push_span(if checked { "[x] " } else { "[ ] " }, Style::bold_marker());
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                self.push_span(html.as_ref(), Style::quote())
            }
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                self.push_span(math.as_ref(), Style::code())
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
                self.code = Some(CodeState::new(kind));
            }
            Tag::List(start) => {
                self.flush_paragraph();
                self.lists.push(ListState::new(start));
            }
            Tag::Item => {
                self.flush_paragraph();
                let depth = self.lists.len().saturating_sub(1);
                self.item = Some(ItemState::new(self.lists.last_mut(), depth));
            }
            Tag::Table(aligns) => {
                self.flush_paragraph();
                self.table = Some(TableState::new(aligns));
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
            Tag::Emphasis | Tag::Strong | Tag::Strikethrough => {
                let inline = match tag {
                    Tag::Emphasis => InlineStyle::Emphasis,
                    Tag::Strong => InlineStyle::Strong,
                    _ => InlineStyle::Strikethrough,
                };
                self.inline_styles.push(inline);
            }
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
                    table.end_head();
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    table.end_row();
                }
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inline);
                if let Some(table) = &mut self.table {
                    table.push_cell(cell);
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Image => {
                self.inline_styles.pop();
            }
            TagEnd::Link => {
                if let Some(InlineStyle::Link { dest, text_start }) = self.inline_styles.pop() {
                    self.close_link(dest, text_start);
                }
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

    /// A link with both a label and a destination shows the destination dimmed.
    fn close_link(&mut self, dest: String, text_start: usize) {
        let label = concat_text(&self.inline[text_start..]);
        if !dest.is_empty() && label != dest {
            self.push_span(&format!(" ({})", dest), Style::quote());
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
            Style::heading(level)
        } else if self.quote_depth > 0 {
            Style::quote()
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
            let marker = std::mem::take(&mut item.marker);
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
        if let Some(code) = self.code.take() {
            self.blocks.push(code.into_block());
        }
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

struct ListState {
    next: u64,
    ordered: bool,
}

impl ListState {
    fn new(start: Option<u64>) -> Self {
        Self {
            next: start.unwrap_or(1),
            ordered: start.is_some(),
        }
    }

    /// The marker for the item this list opens next; bullets repeat, numbers advance.
    fn marker(&mut self) -> String {
        if self.ordered {
            let marker = format!("{}. ", self.next);
            self.next += 1;
            marker
        } else {
            "• ".to_string()
        }
    }
}

struct ItemState {
    marker: String,
    depth: usize,
}

impl ItemState {
    fn new(list: Option<&mut ListState>, depth: usize) -> Self {
        Self {
            marker: list.map_or_else(|| "• ".to_string(), ListState::marker),
            depth,
        }
    }
}

struct CodeState {
    language: Option<String>,
    text: String,
}

impl CodeState {
    fn new(kind: CodeBlockKind<'_>) -> Self {
        Self {
            language: match kind {
                CodeBlockKind::Fenced(language) if !language.is_empty() => {
                    Some(language.to_string())
                }
                _ => None,
            },
            text: String::new(),
        }
    }

    fn into_block(self) -> Block {
        let mut lines = split_lines(&self.text);
        if lines.last().is_some_and(|line| line.is_empty()) {
            lines.pop();
        }
        Block::Code {
            language: self.language,
            lines,
        }
    }
}

#[derive(Default)]
struct TableState {
    aligns: Vec<Align>,
    header: Vec<Vec<Span>>,
    rows: Vec<Vec<Vec<Span>>>,
    in_head: bool,
    row: Vec<Vec<Span>>,
}

impl TableState {
    fn new(aligns: Vec<Alignment>) -> Self {
        Self {
            aligns: aligns.into_iter().map(Align::from_pulldown).collect(),
            ..Self::default()
        }
    }

    fn push_cell(&mut self, cell: Vec<Span>) {
        self.row.push(cell);
    }

    fn end_row(&mut self) {
        let row = std::mem::take(&mut self.row);
        if self.in_head {
            self.header = row;
        } else {
            self.rows.push(row);
        }
    }

    /// `TableHead` may contain cells directly, or a `TableRow` depending on how the
    /// events are grouped, so the header is whatever the row left behind.
    fn end_head(&mut self) {
        self.in_head = false;
        if self.header.is_empty() && !self.row.is_empty() {
            self.header = std::mem::take(&mut self.row);
        }
        self.row.clear();
    }
}
