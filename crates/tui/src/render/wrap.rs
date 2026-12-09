use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::markdown::{Span, Style};

use super::RenderedLine;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkKind {
    Word,
    Space,
    Newline,
}

struct Chunk {
    kind: ChunkKind,
    spans: Vec<Span>,
    width: usize,
}

#[derive(Default)]
struct ChunkBuilder {
    chunks: Vec<Chunk>,
    kind: Option<ChunkKind>,
    spans: Vec<Span>,
    width: usize,
}

impl ChunkBuilder {
    fn start(&mut self, kind: ChunkKind) {
        if self.kind != Some(kind) {
            self.flush();
            self.kind = Some(kind);
        }
    }

    fn word_char(&mut self, ch: char, style: Style) {
        self.start(ChunkKind::Word);
        let width = char_width(ch);
        if let Some(last) = self.spans.last_mut()
            && last.style == style
        {
            last.text.push(ch);
        } else {
            self.spans.push(Span::new(ch.to_string(), style));
        }
        self.width += width;
    }

    fn space(&mut self, style: Style) {
        self.start(ChunkKind::Space);
        if self.spans.is_empty() {
            self.spans.push(Span::new(" ", style));
        }
    }

    fn newline(&mut self) {
        self.flush();
        self.chunks.push(Chunk {
            kind: ChunkKind::Newline,
            spans: Vec::new(),
            width: 0,
        });
        self.kind = None;
    }

    fn flush(&mut self) {
        if let Some(kind) = self.kind.take()
            && !self.spans.is_empty()
        {
            self.chunks.push(Chunk {
                kind,
                spans: std::mem::take(&mut self.spans),
                width: self.width,
            });
        }
        self.spans.clear();
        self.width = 0;
    }

    fn finish(mut self) -> Vec<Chunk> {
        self.flush();
        self.chunks
    }
}

fn tokenize(spans: &[Span], base: Style) -> Vec<Chunk> {
    let mut builder = ChunkBuilder::default();
    for span in spans {
        let style = base.merge(span.style);
        for ch in span.text.chars() {
            if ch == '\n' {
                builder.newline();
            } else if ch.is_whitespace() {
                builder.space(style);
            } else {
                builder.word_char(ch, style);
            }
        }
    }
    builder.finish()
}

pub(super) fn wrap_spans(
    spans: &[Span],
    width: usize,
    first_prefix: &[Span],
    rest_prefix: &[Span],
    base: Style,
    out: &mut Vec<RenderedLine>,
) {
    let tokens = tokenize(spans, base);
    wrap_tokens(&tokens, width.max(1), first_prefix, rest_prefix, out);
}

fn wrap_tokens(
    tokens: &[Chunk],
    width: usize,
    first_prefix: &[Span],
    rest_prefix: &[Span],
    out: &mut Vec<RenderedLine>,
) {
    let mut line = first_prefix.to_vec();
    let mut line_width = spans_width(&line);
    let mut has_content = false;
    let mut pending_space: Option<Style> = None;
    let mut emitted = false;
    let rest_width = spans_width(rest_prefix);

    for token in tokens {
        match token.kind {
            ChunkKind::Newline => {
                out.push(RenderedLine {
                    spans: std::mem::take(&mut line),
                });
                line = rest_prefix.to_vec();
                line_width = rest_width;
                has_content = false;
                pending_space = None;
                emitted = true;
            }
            ChunkKind::Space => {
                if has_content {
                    pending_space = token.spans.first().map(|span| span.style);
                }
            }
            ChunkKind::Word => {
                if has_content && pending_space.is_some() {
                    if line_width + 1 + token.width <= width {
                        push_span_merged(
                            &mut line,
                            Span::new(" ", pending_space.unwrap_or_default()),
                        );
                        line_width += 1;
                    } else {
                        out.push(RenderedLine {
                            spans: std::mem::take(&mut line),
                        });
                        line = rest_prefix.to_vec();
                        line_width = rest_width;
                        has_content = false;
                    }
                }
                pending_space = None;

                if line_width + token.width <= width {
                    append_spans(&mut line, &token.spans);
                    line_width += token.width;
                    has_content = true;
                    continue;
                }

                if has_content {
                    out.push(RenderedLine {
                        spans: std::mem::take(&mut line),
                    });
                    line = rest_prefix.to_vec();
                    line_width = rest_width;
                }

                let mut remaining = token.spans.clone();
                loop {
                    let available = width.saturating_sub(line_width).max(1);
                    let (head, tail) = split_spans_at_width(&remaining, available);
                    append_spans(&mut line, &head);
                    line_width += spans_width(&head);
                    has_content = true;
                    if tail.is_empty() {
                        break;
                    }
                    out.push(RenderedLine {
                        spans: std::mem::take(&mut line),
                    });
                    line = rest_prefix.to_vec();
                    line_width = rest_width;
                    remaining = tail;
                }
            }
        }
    }

    if has_content || !emitted {
        out.push(RenderedLine { spans: line });
    }
}

pub(super) fn append_spans(target: &mut Vec<Span>, spans: &[Span]) {
    for span in spans {
        push_span_merged(target, span.clone());
    }
}

pub(crate) fn push_span_merged(target: &mut Vec<Span>, span: Span) {
    if span.text.is_empty() {
        return;
    }
    if let Some(last) = target.last_mut()
        && last.style == span.style
    {
        last.text.push_str(&span.text);
    } else {
        target.push(span);
    }
}

/// Splits styled spans at a display-width boundary. At least one character is
/// taken even when it is wider than `max`, which avoids forward-progress loops.
fn split_spans_at_width(spans: &[Span], max: usize) -> (Vec<Span>, Vec<Span>) {
    let max = max.max(1);
    let mut head = Vec::new();
    let mut width = 0;

    for (index, span) in spans.iter().enumerate() {
        let mut taken = String::new();
        let mut rest = String::new();
        let mut counting = true;

        for ch in span.text.chars() {
            let char_width = char_width(ch);
            let fits = width + char_width <= max;
            if counting && (fits || (head.is_empty() && taken.is_empty())) {
                taken.push(ch);
                width += char_width;
            } else {
                counting = false;
                rest.push(ch);
            }
        }

        push_span_merged(&mut head, Span::new(taken, span.style));
        if !rest.is_empty() || index + 1 < spans.len() {
            let mut tail = Vec::new();
            push_span_merged(&mut tail, Span::new(rest, span.style));
            for span in &spans[index + 1..] {
                push_span_merged(&mut tail, span.clone());
            }
            return (head, tail);
        }
    }

    (head, Vec::new())
}

pub(crate) fn split_str_at_width(text: &str, max: usize) -> (String, String) {
    let max = max.max(1);
    let mut width = 0;
    let mut split = text.len();

    for (index, ch) in text.char_indices() {
        let char_width = char_width(ch);
        if width + char_width > max && width > 0 {
            split = index;
            break;
        }
        width += char_width;
        split = index + ch.len_utf8();
    }

    (text[..split].to_string(), text[split..].to_string())
}

pub(crate) fn expand_tabs(text: &str) -> String {
    let mut expanded = String::new();
    for ch in text.chars() {
        match ch {
            '\t' => expanded.push_str("    "),
            ch if ch.is_control() => {}
            ch => expanded.push(ch),
        }
    }
    expanded
}

pub(crate) fn clip_to_width(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let mut clipped = String::new();
    let mut width = 0;
    for ch in text.chars() {
        if ch.is_control() {
            continue;
        }
        let char_width = char_width(ch);
        if width + char_width > max {
            break;
        }
        clipped.push(ch);
        width += char_width;
    }
    clipped
}

pub(crate) fn text_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

pub(super) fn char_width(ch: char) -> usize {
    UnicodeWidthChar::width(ch).unwrap_or(0)
}

pub(crate) fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|span| text_width(&span.text)).sum()
}
