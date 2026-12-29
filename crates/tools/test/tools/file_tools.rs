use super::*;

#[test]
fn clip_tool_output_keeps_the_head_and_tail() {
    let text = format!(
        "{}MIDDLE{}",
        "h".repeat(MAX_TOOL_OUTPUT_CHARS),
        "t".repeat(MAX_TOOL_OUTPUT_CHARS)
    );
    let clipped = clip_tool_output(text);
    assert!(clipped.starts_with("hhhh"), "{}", clipped);
    assert!(clipped.ends_with("tttt"), "{}", clipped);
    assert!(!clipped.contains("MIDDLE"), "{}", clipped);
    assert!(clipped.contains("tool output truncated"), "{}", clipped);
    assert!(clipped.chars().count() < MAX_TOOL_OUTPUT_CHARS * 2);
}

#[test]
fn clip_tool_output_leaves_small_results_alone() {
    assert_eq!(clip_tool_output("short".to_string()), "short");
}

#[test]
fn read_file_returns_the_whole_file_when_it_fits() {
    let dir = temp_dir("read-file-whole");
    let path = dir.join("small.txt");
    let body: String = (1..=1_000).map(|n| format!("line {n}\n")).collect();
    fs::write(&path, &body).expect("write");

    let result = read_file(path.to_str().expect("utf-8 path"), 1, None).expect("read");
    // Transparent pagination means no page at all for a file that fits: the
    // model gets every line, in order, with no footer to follow.
    assert_eq!(result, body);
    assert!(!result.contains("[read_file:"));
    assert!(!result.contains("tool output truncated"));
}

#[test]
fn read_file_preserves_crlf_line_endings() {
    let dir = temp_dir("read-file-crlf");
    let path = dir.join("windows.txt");
    // Line endings must survive the read: an LF-only rendering would make every
    // snippet the model copies from it unmatchable by `str_replace`.
    let body = "one\r\ntwo\r\n";
    fs::write(&path, body).expect("write");

    let result = read_file(path.to_str().expect("utf-8 path"), 1, None).expect("read");
    assert_eq!(result, body);
}

#[test]
fn read_file_stops_at_the_read_budget_and_names_the_rest() {
    let dir = temp_dir("read-file-budget");
    let path = dir.join("long.txt");
    let body: String = (1..=8_000).map(|n| format!("line {n}\n")).collect();
    fs::write(&path, body).expect("write");

    let result = read_file(path.to_str().expect("utf-8 path"), 1, None).expect("read");
    assert!(
        result.contains("has 8000 lines; showing lines 1-"),
        "{}",
        &result[result.len().saturating_sub(200)..]
    );
    assert!(result.contains("call read_lines with start="), "{}", result);
    // The whole point: stay under the global clip, which would drop the middle.
    assert!(result.chars().count() <= READ_MAX_CHARS + 500);
    assert!(!result.contains("tool output truncated"));
}

#[test]
fn read_file_returns_a_long_line_whole_when_it_fits() {
    let dir = temp_dir("read-file-long-line");
    let path = dir.join("min.js");
    // A 10 kB line is large but still fits one tool result, so it must not be
    // clipped just for being long.
    let line = "x".repeat(10_000);
    fs::write(&path, format!("{line}\ntail\n")).expect("write");

    let result = read_file(path.to_str().expect("utf-8 path"), 1, None).expect("read");
    assert!(result.contains(&line), "long line was clipped");
    assert!(result.contains("tail"), "{}", result);
    assert!(!result.contains("[read_file:"), "{}", result);
}

#[test]
fn read_file_clips_a_line_larger_than_the_whole_budget() {
    let dir = temp_dir("read-file-huge-line");
    let path = dir.join("one-line.txt");
    let line = "z".repeat(READ_MAX_CHARS + 10_000);
    fs::write(&path, line).expect("write");

    let result = read_file(path.to_str().expect("utf-8 path"), 1, None).expect("read");
    assert!(result.contains("(line 1 is clipped)"), "{}", result);
    assert!(
        result.contains("distinctive substring with grep"),
        "{}",
        result
    );
    assert!(result.chars().count() <= READ_MAX_CHARS + 500);
}

#[test]
fn read_lines_reports_a_start_past_the_end() {
    let dir = temp_dir("read-lines-past-end");
    let path = dir.join("small.txt");
    fs::write(&path, "one\ntwo\nthree\n").expect("write");

    let result = read_file_lines(path.to_str().expect("utf-8 path"), 10, None).expect("read");
    // Clamping used to return the last line, which reads as a successful read of
    // the wrong part of the file.
    assert!(
        result.contains("past the end of the file (3 lines)"),
        "{}",
        result
    );
}

#[test]
fn read_lines_is_bounded_and_says_where_to_continue() {
    let dir = temp_dir("read-lines-budget");
    let path = dir.join("long.txt");
    let body: String = (1..=8_000).map(|n| format!("line {n}\n")).collect();
    fs::write(&path, body).expect("write");

    let result = read_file_lines(path.to_str().expect("utf-8 path"), 1, None).expect("read");
    assert!(result.contains("of 8000 lines"), "{}", result);
    assert!(result.contains("call again with start="), "{}", result);
    assert!(result.chars().count() <= READ_MAX_CHARS + 500);
}

#[test]
fn read_file_returns_a_requested_line_range() {
    let dir = temp_dir("read-file-range");
    let path = dir.join("small.txt");
    fs::write(&path, "one\ntwo\nthree\n").expect("write");

    let result = read_file(path.to_str().expect("utf-8 path"), 2, Some(3)).expect("read");
    assert_eq!(result, "two\nthree\n");
}

#[test]
fn read_file_reports_a_start_past_the_end() {
    let dir = temp_dir("read-file-past-end");
    let path = dir.join("small.txt");
    fs::write(&path, "one\ntwo\nthree\n").expect("write");

    let result = read_file(path.to_str().expect("utf-8 path"), 10, None).expect("read");
    assert!(
        result.contains("past the end of the file (3 lines)"),
        "{}",
        result
    );
}

#[test]
fn read_lines_returns_a_short_range_whole() {
    let dir = temp_dir("read-lines-whole");
    let path = dir.join("small.txt");
    fs::write(&path, "one\ntwo\nthree\n").expect("write");

    let result = read_file_lines(path.to_str().expect("utf-8 path"), 2, Some(3)).expect("read");
    assert_eq!(result, "2: two\n3: three\n");
}

#[test]
fn grep_match_lines_are_clipped() {
    let long = format!("src/main.rs:1:{}", "y".repeat(5_000));
    let clipped = clip_match_line(&long);
    assert!(clipped.chars().count() <= GREP_LINE_MAX_CHARS + 1);
    assert!(clipped.ends_with('…'));
    assert_eq!(
        clip_match_line("src/main.rs:2:short"),
        "src/main.rs:2:short"
    );
}
