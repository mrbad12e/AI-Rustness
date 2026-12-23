use super::*;
use crossterm::style::Color;

#[test]
fn str_replace_is_drawn_as_a_diff_instead_of_json() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "str_replace".to_string(),
        arguments: r#"{"path":"src/lib.rs","old_str":"let a = 1;","new_str":"let a = 2;"}"#
            .to_string(),
    });
    app.apply(Update::Tool {
        name: "str_replace".to_string(),
        text: "[tool result: str_replace]\nReplaced 1 occurrence(s) in src/lib.rs".to_string(),
        is_error: false,
    });

    let text = rendered(&app);
    assert!(text.contains("→ str_replace src/lib.rs"));
    assert!(text.contains("- let a = 1;"));
    assert!(text.contains("+ let a = 2;"));
    assert!(!text.contains("old_str"));
    assert!(!text.contains("Replaced 1 occurrence(s)"));

    // The result names the line the edit landed on, so Ctrl-O shows it.
    app.handle_key(ctrl(KeyCode::Char('o')));
    assert!(rendered(&app).contains("Replaced 1 occurrence(s)"));
}

#[test]
fn write_file_tool_call_shows_path_and_size_not_content() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "write_file".to_string(),
        arguments: serde_json::json!({
            "path": "src/lib.rs",
            "content": "one\ntwo\nthree\n",
        })
        .to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("→ write_file src/lib.rs"), "{}", text);
    assert!(text.contains("+3 lines"), "{}", text);
    assert!(!text.contains("one"), "{}", text);
    assert!(!text.contains("content"), "{}", text);
    assert!(!text.contains("\"path\""), "{}", text);
}

#[test]
fn short_multiline_bash_tool_call_previews_its_body() {
    let mut app = App::new("t");
    let command = "python3 << 'PYEOF'\nimport os\nprint(os.getcwd())\nPYEOF";
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": command}).to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("→ bash python3 << 'PYEOF'"), "{}", text);
    // Four lines fit in the preview, so nothing is hidden and there is no
    // expand marker to chase.
    assert!(text.contains("│ import os"), "{}", text);
    assert!(text.contains("│ PYEOF"), "{}", text);
    assert!(!text.contains("more lines"), "{}", text);
}

#[test]
fn long_bash_tool_call_previews_four_lines_then_ctrl_bracket_expands() {
    let mut app = App::new("t");
    let command = (0..10)
        .map(|index| format!("echo step-{index}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": command}).to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("→ bash echo step-0"), "{}", text);
    // First line is the header; three body lines complete the four-line preview.
    assert!(text.contains("│ echo step-1"), "{}", text);
    assert!(text.contains("│ echo step-3"), "{}", text);
    assert!(!text.contains("│ echo step-4"), "{}", text);
    assert!(text.contains("6 more lines · Ctrl-] expand"), "{}", text);

    let screen = draw_screen(&mut app, 60, 24);
    assert!(screen.contains("Ctrl-] expand"), "{screen}");
    let (row, entry) = (0..app.row_to_entry.len())
        .find_map(|row| {
            let entry = app.row_to_entry[row];
            (app.entries()[entry].role == Role::ToolCall).then_some((row, entry))
        })
        .expect("the bash request row must be on screen");
    let action = app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row: (row + 1) as u16,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(action, Some(Action::ToggleCollapse(entry)));
    app.toggle_collapse(entry);

    let text = rendered(&app);
    assert!(text.contains("│ echo step-9"), "{}", text);
    assert!(text.contains("Ctrl-] collapse"), "{}", text);

    // Clicking again returns to the four-line preview.
    app.toggle_collapse(entry);
    assert!(!rendered(&app).contains("│ echo step-4"));
}

#[test]
fn bash_result_uses_a_success_background_without_changing_thinking_style() {
    let mut app = App::new("t");
    app.apply(Update::Thinking("reasoning".to_string()));
    app.apply(Update::Tool {
        name: "bash".to_string(),
        text: "[tool result: bash]\ncommand output".to_string(),
        is_error: false,
    });

    let lines = wrapped_lines(app.entries(), 40, app.shows_tool_output()).0;
    let output = lines
        .iter()
        .find(|line| line.text().contains("command output"))
        .expect("bash output row");
    assert!(output.spans.iter().all(|span| {
        span.style.bg
            == Some(Color::Rgb {
                r: 166,
                g: 227,
                b: 161,
            })
    }));

    let thinking = lines
        .iter()
        .find(|line| line.text().contains("reasoning"))
        .expect("thinking row");
    assert!(thinking.spans.iter().all(|span| span.style.bg.is_none()));
}

#[test]
fn bash_request_uses_the_running_background_until_result_arrives() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": "cargo test"}).to_string(),
    });

    let lines = wrapped_lines(app.entries(), 40, app.shows_tool_output()).0;
    let command = lines
        .iter()
        .find(|line| line.text().contains("→ bash cargo test"))
        .expect("bash command row");
    assert!(command.spans.iter().all(|span| {
        span.style.bg
            == Some(Color::Rgb {
                r: 249,
                g: 226,
                b: 175,
            })
    }));
}

#[test]
fn failed_bash_command_and_output_share_the_failed_background() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": "cargo test"}).to_string(),
    });
    app.apply(Update::Tool {
        name: "bash".to_string(),
        text: "[tool error: bash]\nfailed output".to_string(),
        is_error: true,
    });

    let lines = wrapped_lines(app.entries(), 40, app.shows_tool_output()).0;
    for needle in ["→ bash cargo test", "failed output"] {
        let line = lines
            .iter()
            .find(|line| line.text().contains(needle))
            .expect("bash row");
        assert!(line.spans.iter().all(|span| {
            span.style.bg
                == Some(Color::Rgb {
                    r: 243,
                    g: 139,
                    b: 168,
                })
        }));
    }
}

#[test]
fn bash_preview_notes_share_the_surrounding_background() {
    let running = Color::Rgb {
        r: 249,
        g: 226,
        b: 175,
    };
    let success = Color::Rgb {
        r: 166,
        g: 227,
        b: 161,
    };
    let failed = Color::Rgb {
        r: 243,
        g: 139,
        b: 168,
    };
    for command in ["echo long-command".repeat(10), "echo step\n".repeat(10)] {
        for status in [None, Some(false), Some(true)] {
            let mut app = App::new("t");
            app.apply(Update::ToolCall {
                name: "bash".to_string(),
                arguments: serde_json::json!({"command": command}).to_string(),
            });
            if let Some(is_error) = status {
                app.apply(Update::Tool {
                    name: "bash".to_string(),
                    text: format!("[tool result: bash]\n{}", "output\n".repeat(10)),
                    is_error,
                });
            }
            let expected = match status {
                None => running,
                Some(false) => success,
                Some(true) => failed,
            };
            for expanded in [false, true] {
                if expanded {
                    for index in 0..app.entries().len() {
                        app.toggle_collapse(index);
                    }
                }
                let lines = wrapped_lines(app.entries(), 60, app.shows_tool_output()).0;
                let notes: Vec<_> = lines
                    .iter()
                    .filter(|line| line.text().contains("Ctrl-]"))
                    .collect();
                assert!(!notes.is_empty());
                for note in notes {
                    assert!(
                        note.spans
                            .iter()
                            .all(|span| span.style.bg == Some(expected)),
                        "{}",
                        note.text()
                    );
                }
            }
        }
    }
}

#[test]
fn bash_failure_report_is_red_even_without_the_tool_error_flag() {
    for prefix in ["", "[tool result: bash]\n"] {
        for report in [
            "command exited with status 101: error: test failed, to rerun pass `--lib`",
            "command was killed by a signal before it finished. This is not a timeout",
        ] {
            let mut app = App::new("t");
            app.apply(Update::ToolCall {
                name: "bash".to_string(),
                arguments: serde_json::json!({"command": "cargo test"}).to_string(),
            });
            // Populate the request's layout cache before its status changes.
            draw_screen(&mut app, 60, 24);
            app.apply(Update::Tool {
                name: "bash".to_string(),
                text: format!("{prefix}{report}"),
                is_error: false,
            });
            assert_eq!(app.entries().last().unwrap().role, Role::Error);
            let lines = wrapped_lines(app.entries(), 60, app.shows_tool_output()).0;
            for line in lines {
                assert!(
                    line.spans.iter().all(|span| span.style.bg
                        == Some(Color::Rgb {
                            r: 243,
                            g: 139,
                            b: 168,
                        })),
                    "{}",
                    line.text()
                );
            }
        }
    }
}

#[test]
fn edit_tool_sections_use_the_yellow_background() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "str_replace".to_string(),
        arguments: serde_json::json!({
            "path": "src/lib.rs",
            "old_str": "old",
            "new_str": "new",
        })
        .to_string(),
    });
    app.apply(Update::ToolCall {
        name: "write_file".to_string(),
        arguments: serde_json::json!({
            "path": "src/main.rs",
            "content": "one\ntwo",
        })
        .to_string(),
    });

    let lines = wrapped_lines(app.entries(), 40, app.shows_tool_output()).0;
    for needle in [
        "→ str_replace src/lib.rs",
        "- old",
        "→ write_file src/main.rs",
        "+2 lines",
    ] {
        let line = lines
            .iter()
            .find(|line| line.text().contains(needle))
            .expect("edit row");
        assert!(line.spans.iter().all(|span| {
            span.style.bg
                == Some(Color::Rgb {
                    r: 249,
                    g: 226,
                    b: 175,
                })
        }));
    }
}

#[test]
fn tool_sections_are_wrapped_to_the_full_main_width() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": "cargo test"}).to_string(),
    });
    app.apply(Update::Tool {
        name: "bash".to_string(),
        text: "[tool result: bash]\nlong command output".to_string(),
        is_error: false,
    });
    app.apply(Update::ToolCall {
        name: "str_replace".to_string(),
        arguments: serde_json::json!({
            "path": "src/lib.rs",
            "old_str": "old",
            "new_str": "new",
        })
        .to_string(),
    });

    let lines = wrapped_lines(app.entries(), 40, app.shows_tool_output()).0;
    for needle in [
        "→ bash cargo test",
        "long command output",
        "→ str_replace src/lib.rs",
    ] {
        let line = lines
            .iter()
            .find(|line| line.text().contains(needle))
            .expect("tool row");
        assert_eq!(line.width(), 40, "{needle}");
        assert!(line.text().starts_with('│'), "{needle}: {}", line.text());
        assert!(line.text().ends_with('│'), "{needle}: {}", line.text());
    }
}

#[test]
fn bash_result_previews_four_lines_then_ctrl_bracket_expands() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": "make"}).to_string(),
    });
    let output = (0..8)
        .map(|index| format!("build line {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.apply(Update::Tool {
        name: "bash".to_string(),
        text: format!("[tool result: bash]\n{output}"),
        is_error: false,
    });

    // Successful shell output is previewed without Ctrl-O, unlike other tools.
    let text = rendered(&app);
    assert!(text.contains("│ build line 0"), "{}", text);
    assert!(text.contains("│ build line 3"), "{}", text);
    assert!(!text.contains("build line 4"), "{}", text);
    assert!(text.contains("4 more lines · Ctrl-] expand"), "{}", text);
    assert!(!text.contains("[tool result:"), "{}", text);

    let screen = draw_screen(&mut app, 60, 24);
    let _ = screen;
    let entry = (0..app.entries().len())
        .find(|index| app.entries()[*index].role == Role::Tool)
        .expect("the result row must exist");
    app.toggle_collapse(entry);

    let text = rendered(&app);
    assert!(text.contains("│ build line 7"), "{}", text);
    assert!(text.contains("Ctrl-] collapse"), "{}", text);
}

#[test]
fn bash_error_output_previews_four_lines_then_ctrl_bracket_expands() {
    let mut app = App::new("t");
    let output = (0..8)
        .map(|index| format!("test failure detail {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.apply(Update::Tool {
        name: "bash".to_string(),
        text: format!("[tool error: bash]\n{output}"),
        is_error: true,
    });

    let text = rendered(&app);
    assert!(text.contains("test failure detail 0"), "{text}");
    assert!(text.contains("test failure detail 2"), "{text}");
    assert!(!text.contains("test failure detail 3"), "{text}");
    assert!(text.contains("5 more lines · Ctrl-] expand"), "{text}");

    let entry = (0..app.entries().len())
        .find(|index| app.entries()[*index].role == Role::Error)
        .expect("the error result row must exist");
    app.toggle_collapse(entry);
    let text = rendered(&app);
    assert!(text.contains("test failure detail 7"), "{text}");
    assert!(text.contains("Ctrl-] collapse"), "{text}");
}

#[test]
fn ctrl_bracket_toggles_the_latest_collapsible_bash_row() {
    let mut app = App::new("t");
    let output = (0..8)
        .map(|index| format!("failure {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.apply(Update::Tool {
        name: "bash".to_string(),
        text: format!("[tool error: bash]\n{output}"),
        is_error: true,
    });

    app.handle_key(ctrl(KeyCode::Char(']')));
    assert!(rendered(&app).contains("failure 7"));
    app.handle_key(ctrl(KeyCode::Char(']')));
    assert!(!rendered(&app).contains("failure 7"));
}

#[test]
fn bash_output_with_no_body_says_so() {
    let mut app = App::new("t");
    app.apply(Update::Tool {
        name: "bash".to_string(),
        text: "[tool result: bash]\n".to_string(),
        is_error: false,
    });

    assert!(rendered(&app).contains("(no output)"), "{}", rendered(&app));
}

#[test]
fn long_single_line_bash_command_is_clipped() {
    let mut app = App::new("t");
    let command = format!("cargo {}", "x".repeat(200));
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": command}).to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("→ bash cargo "), "{}", text);
    assert!(text.contains('…'), "{}", text);
    assert!(!text.contains(&"x".repeat(200)), "{}", text);
}

#[test]
fn long_single_line_bash_expands_below_the_header() {
    let mut app = App::new("t");
    let command = format!("cargo {}", "x".repeat(120));
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": command}).to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("Ctrl-] expand"), "{}", text);
    let wrapped = |text: &str| {
        text.lines()
            .filter(|line| line.starts_with("││ ") && line.contains('x'))
            .count()
    };
    assert_eq!(
        wrapped(&text),
        0,
        "a long one-liner is clipped before expanding"
    );

    app.toggle_collapse(0);
    let text = rendered(&app);
    assert!(wrapped(&text) >= 3, "{text}");
    assert!(text.contains("Ctrl-] collapse"), "{}", text);
}

#[test]
fn short_bash_tool_call_stays_on_one_line() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": "cargo test"}).to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("→ bash cargo test"), "{}", text);
    assert!(!text.contains('…'), "{}", text);
}

#[test]
fn write_file_preview_expands_with_ctrl_o() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "write_file".to_string(),
        arguments: serde_json::json!({
            "path": "src/lib.rs",
            "content": "one\ntwo\nthree\n",
        })
        .to_string(),
    });

    assert!(!rendered(&app).contains("+ one"));
    app.handle_key(ctrl(KeyCode::Char('o')));
    let text = rendered(&app);
    assert!(text.contains("+ one"), "{}", text);
    assert!(text.contains("+ three"), "{}", text);
}

#[test]
fn long_bash_body_expands_with_ctrl_o() {
    let mut app = App::new("t");
    let command = "python3 << 'PYEOF'\nimport os\nprint(1)\nprint(2)\nprint(3)\nPYEOF";
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": command}).to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("│ import os"), "{}", text);
    assert!(!text.contains("│ PYEOF"), "{}", text);

    app.handle_key(ctrl(KeyCode::Char('o')));
    let text = rendered(&app);
    assert!(text.contains("│ import os"), "{}", text);
    assert!(text.contains("│ PYEOF"), "{}", text);
}

#[test]
fn whole_file_diff_arguments_are_capped() {
    let mut app = App::new("t");
    let old_str = (0..12)
        .map(|index| format!("old {}", index))
        .collect::<Vec<_>>()
        .join("\\n");
    app.apply(Update::ToolCall {
        name: "str_replace".to_string(),
        arguments: format!(
            r#"{{"path":"x.rs","old_str":"{}","new_str":"new"}}"#,
            old_str
        ),
    });

    let text = rendered(&app);
    assert!(text.contains("- old 0"));
    assert!(text.contains("- old 7"));
    assert!(!text.contains("- old 8"));
    assert!(text.contains("… 4 more lines"));
}
