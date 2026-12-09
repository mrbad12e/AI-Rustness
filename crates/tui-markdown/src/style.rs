//! Terminal styling for transcript spans.

use crossterm::style::Color;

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
    /// The palette entries the parser and renderer agree on.
    pub fn bold_marker() -> Self {
        Self {
            bold: true,
            ..Self::default()
        }
    }

    pub fn emphasis() -> Self {
        Self {
            italic: true,
            ..Self::default()
        }
    }

    pub fn link() -> Self {
        Self {
            fg: Some(Color::Blue),
            underline: true,
            ..Self::default()
        }
    }

    /// Highlighted by colour only: no background block.
    pub fn code() -> Self {
        Self {
            fg: Some(Color::Yellow),
            ..Self::default()
        }
    }

    pub fn quote() -> Self {
        Self {
            fg: Some(Color::DarkGrey),
            italic: true,
            ..Self::default()
        }
    }

    pub fn heading(level: u8) -> Self {
        match level {
            1 => Self::fg(Color::Cyan).bolden(),
            2 => Self::fg(Color::Blue).bolden(),
            _ => Self::bold_marker(),
        }
    }

    pub fn fg(color: Color) -> Self {
        Self {
            fg: Some(color),
            ..Self::default()
        }
    }

    pub fn bolden(self) -> Self {
        Self { bold: true, ..self }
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

/// An open inline tag, with the styling it contributes to the spans it wraps.
#[derive(Debug, Clone)]
pub enum InlineStyle {
    Emphasis,
    Strong,
    Strikethrough,
    Link { dest: String, text_start: usize },
    Image,
}

impl InlineStyle {
    pub fn style(&self) -> Style {
        match self {
            InlineStyle::Emphasis => Style::emphasis(),
            InlineStyle::Strong => Style::bold_marker(),
            InlineStyle::Strikethrough => Style {
                crossed: true,
                ..Style::default()
            },
            InlineStyle::Link { .. } => Style::link(),
            InlineStyle::Image => Style::emphasis(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
}

/// A run of spans' text, trimmed — a link's label, for instance.
pub fn concat_text(spans: &[Span]) -> String {
    spans
        .iter()
        .map(|span| span.text.as_str())
        .collect::<String>()
        .trim()
        .to_string()
}

impl Span {
    pub fn new(text: impl Into<String>, style: Style) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }
}
