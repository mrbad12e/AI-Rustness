//! Unit tests for the Markdown parser.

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
