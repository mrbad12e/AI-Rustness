use super::*;

/// Decoy helper used only to exercise the grep and range-reading tools. It is
/// intentionally unused by the rest of the harness.
#[allow(dead_code)]
pub(super) fn decoy_checksum_seed() -> u64 {
    0xCAFE
}

/// Search the web with DuckDuckGo's HTML endpoint and return a few results.
pub(super) fn web_search(query: &str, max_results: usize) -> Result<String, String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("my-rust-harness/0.1.0")
        .build()
        .map_err(|e| format!("web_search: failed to build client: {}", e))?;
    let url = format!("https://html.duckduckgo.com/html/?q={}", url_encode(query));
    let resp = client
        .get(&url)
        .send()
        .map_err(|e| format!("web_search: {}: {}", query, e))?;
    let status = resp.status();
    let text = resp
        .text()
        .map_err(|e| format!("web_search: read body: {}", e))?;
    if !status.is_success() {
        return Err(format!("web_search: HTTP {} for query {:?}", status, query));
    }
    let results = extract_duckduckgo_results(&text, max_results);
    if results.is_empty() {
        return Ok(format!("No results for {:?}", query));
    }
    Ok(results.join("\n\n"))
}

/// Fetch a URL and return its text content (truncated to max_bytes).
pub(super) fn web_fetch(url: &str, max_bytes: usize) -> Result<String, String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("my-rust-harness/0.1.0")
        .build()
        .map_err(|e| format!("web_fetch: failed to build client: {}", e))?;
    let resp = client
        .get(url)
        .send()
        .map_err(|e| format!("web_fetch: {}: {}", url, e))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("web_fetch: HTTP {} for {}", status, url));
    }
    let mut body = Vec::new();
    // `take` caps the download at max_bytes so a large body cannot blow up memory.
    resp.take(max_bytes as u64)
        .read_to_end(&mut body)
        .map_err(|e| format!("web_fetch: read body: {}", e))?;
    let text = String::from_utf8_lossy(&body).to_string();
    let truncated = if body.len() >= max_bytes {
        "\n... truncated"
    } else {
        ""
    };
    Ok(format!("{}: {}{}\n{}", url, status, truncated, text))
}

/// Extract title + URL + snippet from DuckDuckGo HTML result blocks.
pub(super) fn extract_duckduckgo_results(html: &str, max_results: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut search_from = 0;
    while out.len() < max_results {
        let Some(marker_pos) = html[search_from..].find(r#"class="result__a""#) else {
            break;
        };
        let anchor_start = search_from + marker_pos;
        let tag_start = html[..anchor_start].rfind('<').unwrap_or(anchor_start);
        let tag_end = html[anchor_start..]
            .find('>')
            .map(|i| anchor_start + i + 1)
            .unwrap_or(anchor_start);
        let tag = &html[tag_start..tag_end];
        let href = extract_attr(tag, "href").unwrap_or_default();
        let close_a = html[tag_end..]
            .find("</a>")
            .map(|i| tag_end + i)
            .unwrap_or(tag_end);
        let title = strip_tags(&html[tag_end..close_a]).trim().to_string();

        let mut snippet = String::new();
        if let Some(sm) = html[close_a..].find(r#"class="result__snippet""#) {
            let base = close_a + sm;
            let after = html[base..].find('>').map(|i| base + i + 1).unwrap_or(base);
            let end = html[after..]
                .find("</a>")
                .or_else(|| html[after..].find("</div>"))
                .map(|i| after + i)
                .unwrap_or(after);
            snippet = strip_tags(&html[after..end]).trim().to_string();
        }

        let mut entry = String::new();
        if !title.is_empty() {
            entry.push_str(&title);
        }
        if !href.is_empty() {
            entry.push_str(&format!(" ({})", href));
        }
        if !snippet.is_empty() {
            entry.push_str(&format!("\n  {}", snippet));
        }
        if !entry.is_empty() {
            out.push(entry);
        }
        search_from = close_a;
    }
    out
}

pub(super) fn extract_attr(tag: &str, attr: &str) -> Option<String> {
    let pattern = format!("{}=", attr);
    let pos = tag.find(&pattern)?;
    let start = pos + pattern.len();
    let rest = &tag[start..];
    let quote = rest.chars().next()?;
    let end = if quote == '"' || quote == '\'' {
        rest[1..].find(quote).map(|i| i + 1)?
    } else {
        rest.find(|ch: char| ch == ' ' || ch == '>')
            .unwrap_or(rest.len())
    };
    Some(rest[1..end].to_string())
}

/// Remove HTML tags, collapsing nothing (keeps readable text).
pub(super) fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in html.chars() {
        if ch == '<' {
            in_tag = true;
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
    }
    out
}

/// Percent-encode a query string value (alphanumeric and `-_.~` pass through, spaces
/// become `+`, everything else becomes `%XX`).
pub(super) fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}
