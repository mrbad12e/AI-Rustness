use super::*;

#[test]
fn parses_known_commands_and_toggle_values() {
    assert_eq!(Command::parse("/compact"), Some(Command::Compact));
    assert_eq!(Command::parse("/rewind"), Some(Command::Rewind));
    assert_eq!(Command::parse("/init"), Some(Command::Init));
    assert_eq!(Command::parse("/history"), Some(Command::History));
    assert_eq!(Command::parse("/sessions"), Some(Command::Sessions));
    assert_eq!(Command::parse("/review"), Some(Command::Review(None)));
    assert_eq!(
        Command::parse("/review src/main.rs"),
        Some(Command::Review(Some("src/main.rs".to_string())))
    );
    assert_eq!(
        Command::parse("/skill"),
        Some(Command::Skill(SkillSubcommand::List))
    );
    assert_eq!(
        Command::parse("/skill list"),
        Some(Command::Skill(SkillSubcommand::List))
    );
    assert_eq!(
        Command::parse("/skill add review"),
        Some(Command::Skill(SkillSubcommand::Add("review".to_string())))
    );
    assert_eq!(
        Command::parse("/skill add"),
        Some(Command::Skill(SkillSubcommand::Add(String::new())))
    );
    assert_eq!(
        Command::parse("/skill find-skills"),
        Some(Command::Skill(SkillSubcommand::Show(
            "find-skills".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/skill:find-skills"),
        Some(Command::Skill(SkillSubcommand::Show(
            "find-skills".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/skill:find-skills edit"),
        Some(Command::Skill(SkillSubcommand::Edit(
            "find-skills".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/skill:find-skills remove"),
        Some(Command::Skill(SkillSubcommand::Remove(
            "find-skills".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/skill find-skills edit"),
        Some(Command::Skill(SkillSubcommand::Edit(
            "find-skills".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/skill:find-skills bogus"),
        Some(Command::Skill(SkillSubcommand::Invoke(
            "find-skills".to_string(),
            "bogus".to_string()
        )))
    );
    // Anything after the name that is not a management verb is a *task*: the
    // whole remainder, verbatim, because it becomes a prompt.
    assert_eq!(
        Command::parse("/skill:review check the diff of @src/main.rs"),
        Some(Command::Skill(SkillSubcommand::Invoke(
            "review".to_string(),
            "check the diff of @src/main.rs".to_string()
        )))
    );
    // A task keeps its internal spacing: a model reads the line breaks.
    assert_eq!(
        Command::parse("/skill:review  fix\nthe   tests"),
        Some(Command::Skill(SkillSubcommand::Invoke(
            "review".to_string(),
            "fix\nthe   tests".to_string()
        )))
    );
    // The space form works the same way.
    assert_eq!(
        Command::parse("/skill review fix the tests"),
        Some(Command::Skill(SkillSubcommand::Invoke(
            "review".to_string(),
            "fix the tests".to_string()
        )))
    );
    // A verb only wins when it is the last word: a task may start with one.
    assert_eq!(
        Command::parse("/skill:design remove the unused column"),
        Some(Command::Skill(SkillSubcommand::Invoke(
            "design".to_string(),
            "remove the unused column".to_string()
        )))
    );
    // `show`, `use` and `load` are aliases of Show.
    assert_eq!(
        Command::parse("/skill:design show"),
        Some(Command::Skill(SkillSubcommand::Show("design".to_string())))
    );
    assert_eq!(
        Command::parse("/skill:design use"),
        Some(Command::Skill(SkillSubcommand::Show("design".to_string())))
    );
    assert_eq!(
        Command::parse("/skill:design load"),
        Some(Command::Skill(SkillSubcommand::Show("design".to_string())))
    );
    // Any other trailing word is a task, not an error: a skill named in a
    // command followed by words is the invocation this command exists for.
    assert_eq!(
        Command::parse("/skill:design bogus"),
        Some(Command::Skill(SkillSubcommand::Invoke(
            "design".to_string(),
            "bogus".to_string()
        )))
    );
    // Verbs are case-insensitive, so a shouted verb is not an error.
    assert_eq!(
        Command::parse("/skill:design SHOW"),
        Some(Command::Skill(SkillSubcommand::Show("design".to_string())))
    );
    assert_eq!(
        Command::parse("/skill:Find-Skills REMOVE"),
        Some(Command::Skill(SkillSubcommand::Remove(
            "Find-Skills".to_string()
        )))
    );
    // `/skill:list` also lists rather than looking for a skill named "list".
    assert_eq!(
        Command::parse("/skill:list"),
        Some(Command::Skill(SkillSubcommand::List))
    );
    // `/skill list` with a trailing verb treats "list" as a skill name.
    assert_eq!(
        Command::parse("/skill list remove"),
        Some(Command::Skill(SkillSubcommand::Remove("list".to_string())))
    );
    // `/memorize` carries the rest of the line verbatim: the task decides which
    // terms the gather stage searches for, so its spacing must survive.
    assert_eq!(
        Command::parse("/memorize  the bwrap fix "),
        Some(Command::Memorize("the bwrap fix".to_string()))
    );
    assert_eq!(
        Command::parse("/memorize tidy up:\nmemory"),
        Some(Command::Memorize("tidy up:\nmemory".to_string()))
    );
    // A bare `/memorize` is parsed rather than rejected, so `handle` can print the
    // usage instead of the line looking like a prompt.
    assert_eq!(
        Command::parse("/memorize"),
        Some(Command::Memorize(String::new()))
    );
    assert_eq!(Command::parse("/clear"), Some(Command::Clear));
    assert_eq!(Command::parse("/doctor"), Some(Command::Doctor));
    // `[json|markdown]` is optional; a bare `/export` is a readable Markdown
    // file in the launch directory.
    assert_eq!(
        Command::parse("/export"),
        Some(Command::Export(ExportRequest {
            format: ExportFormat::Markdown,
            path: None,
        }))
    );
    assert_eq!(
        Command::parse("/export json"),
        Some(Command::Export(ExportRequest {
            format: ExportFormat::Json,
            path: None,
        }))
    );
    // The extension selects the format when no word does.
    assert_eq!(
        Command::parse("/export out.json"),
        Some(Command::Export(ExportRequest {
            format: ExportFormat::Json,
            path: Some(PathBuf::from("out.json")),
        }))
    );
    assert_eq!(
        Command::parse("/export notes.md"),
        Some(Command::Export(ExportRequest {
            format: ExportFormat::Markdown,
            path: Some(PathBuf::from("notes.md")),
        }))
    );
    // A format word and a path together.
    assert_eq!(
        Command::parse("/export json out"),
        Some(Command::Export(ExportRequest {
            format: ExportFormat::Json,
            path: Some(PathBuf::from("out")),
        }))
    );
    // The rest of the line is the path, so spaces survive.
    assert_eq!(
        Command::parse("/export my notes.md"),
        Some(Command::Export(ExportRequest {
            format: ExportFormat::Markdown,
            path: Some(PathBuf::from("my notes.md")),
        }))
    );
    assert_eq!(
        Command::parse("/import out.json"),
        Some(Command::Import(PathBuf::from("out.json")))
    );
    assert_eq!(
        Command::parse("/import my transcript.json"),
        Some(Command::Import(PathBuf::from("my transcript.json")))
    );
    // A bare `/import` still parses, so `handle` prints the usage instead of the
    // line looking like a prompt.
    assert_eq!(
        Command::parse("/import"),
        Some(Command::Import(PathBuf::new()))
    );
    assert_eq!(Command::parse("/new"), Some(Command::New));
    assert_eq!(Command::parse("/help"), Some(Command::Help));
    assert_eq!(Command::parse("/provider"), Some(Command::Provider));
    assert_eq!(Command::parse("/models"), Some(Command::Models));
    // `/decide <n>`: `n` is the option number of the pending question, so the
    // parse must keep it verbatim and treat "no number" as "show what's pending".
    assert_eq!(Command::parse("/decide 2"), Some(Command::Decide(2)));
    assert_eq!(Command::parse("/decide"), Some(Command::Decide(0)));
    assert_eq!(Command::parse("/decide two"), Some(Command::Decide(0)));
    assert_eq!(Command::parse("/decide 0"), Some(Command::Decide(0)));
    assert_eq!(
        Command::parse("/decide 3"),
        Some(Command::Decide(3)),
        "a trailing word must not turn the answer into a usage error"
    );
    assert_eq!(
        Command::parse("/stream"),
        Some(Command::Stream(ToggleArg::Toggle))
    );
    assert_eq!(
        Command::parse("/stream on"),
        Some(Command::Stream(ToggleArg::On))
    );
    for value in ["on", "true", "1"] {
        assert_eq!(
            Command::parse(&format!("/stream {}", value)),
            Some(Command::Stream(ToggleArg::On))
        );
    }
    for value in ["off", "false", "0"] {
        assert_eq!(
            Command::parse(&format!("/stream {}", value)),
            Some(Command::Stream(ToggleArg::Off))
        );
    }
    assert_eq!(
        Command::parse("/stream maybe"),
        Some(Command::Stream(ToggleArg::Invalid("maybe".to_string())))
    );
    assert_eq!(
        Command::parse("/thinking low"),
        Some(Command::Thinking(ToggleArg::Invalid("low".into())))
    );
    assert_eq!(
        Command::parse("/effort low"),
        Some(Command::Effort("low".into()))
    );
    assert_eq!(
        Command::parse("/effort"),
        Some(Command::Effort(String::new()))
    );
    assert_eq!(
        Command::parse("/effort default"),
        Some(Command::Effort("default".into()))
    );
    assert_eq!(
        Command::parse("/thinking"),
        Some(Command::Thinking(ToggleArg::Toggle))
    );
    assert_eq!(
        Command::parse("/thinking on"),
        Some(Command::Thinking(ToggleArg::On))
    );
    assert_eq!(
        Command::parse("/thinking off"),
        Some(Command::Thinking(ToggleArg::Off))
    );
    for value in ["on", "true", "1"] {
        assert_eq!(
            Command::parse(&format!("/thinking {}", value)),
            Some(Command::Thinking(ToggleArg::On))
        );
    }
    for value in ["off", "false", "0"] {
        assert_eq!(
            Command::parse(&format!("/thinking {}", value)),
            Some(Command::Thinking(ToggleArg::Off))
        );
    }
    assert_eq!(
        Command::parse("/thinking maybe"),
        Some(Command::Thinking(ToggleArg::Invalid("maybe".to_string())))
    );
    assert_eq!(
        Command::parse("/nope"),
        Some(Command::Unknown("/nope".to_string()))
    );
    assert_eq!(Command::parse("hello"), None);
}
