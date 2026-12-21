use super::*;

#[test]
fn url_encode_encodes_special_characters() {
    assert_eq!(url_encode("hello world"), "hello+world");
    assert_eq!(url_encode("a&b=c"), "a%26b%3Dc");
    assert_eq!(url_encode("rust-lang.org"), "rust-lang.org");
    assert_eq!(url_encode("C++"), "C%2B%2B");
}

#[test]
fn strip_tags_removes_html() {
    assert_eq!(strip_tags("<b>hi</b> there"), "hi there");
    assert_eq!(strip_tags("<a href=\"x\">link</a>"), "link");
    assert_eq!(strip_tags("plain"), "plain");
    assert_eq!(strip_tags(""), "");
}

#[test]
fn extract_duckduckgo_results_parses_result_blocks() {
    let html = r#"<div class="result web-result">
<a class="result__a" href="https://example.com/a">Example A</a>
<span class="result__snippet">Snippet for A</span>
</div>
<div class="result web-result">
<a class="result__a" href="https://example.com/b">Example B</a>
</div>
"#;
    let results = extract_duckduckgo_results(html, 5);
    assert_eq!(results.len(), 2);
    assert!(results[0].contains("Example A"), "{}", results[0]);
    assert!(
        results[0].contains("https://example.com/a"),
        "{}",
        results[0]
    );
    assert!(results[0].contains("Snippet for A"), "{}", results[0]);
    assert!(results[1].contains("Example B"), "{}", results[1]);
    assert!(
        results[1].contains("https://example.com/b"),
        "{}",
        results[1]
    );
}

#[test]
fn extract_duckduckgo_results_respects_max_results() {
    let html = r#"<a class="result__a" href="https://one.com">One</a>
<a class="result__a" href="https://two.com">Two</a>
<a class="result__a" href="https://three.com">Three</a>
"#;
    let results = extract_duckduckgo_results(html, 2);
    assert_eq!(results.len(), 2);
}

#[test]
fn extract_duckduckgo_results_returns_empty_when_no_matches() {
    let results = extract_duckduckgo_results("<html>no results here</html>", 5);
    assert!(results.is_empty());
}
