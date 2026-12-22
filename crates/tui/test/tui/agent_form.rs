use super::*;

#[test]
fn agent_form_starts_at_name_and_steps_through() {
    let mut app = App::new("test");
    app.start_agent_form();
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Name);
    assert_eq!(form.name, "");

    // Enter a name.
    app.set_input("code-reviewer");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Description);
    assert_eq!(form.name, "code-reviewer");
    assert_eq!(app.input(), "");

    // Enter a description.
    app.set_input("reviews pull requests");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Model);
    assert_eq!(form.description, "reviews pull requests");
    assert_eq!(app.input(), "");

    // Preferred model and provider (both optional).
    app.set_input("model-x");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Provider);
    assert_eq!(form.model.as_deref(), Some("model-x"));
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None); // blank provider
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Generate);
    assert_eq!(form.provider, None);
    assert!(form.generating);
    assert_eq!(app.input(), "");

    // Simulate AI generation completing.
    app.set_agent_generated_prompt("You are a code reviewer.");
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Review);
    assert_eq!(form.system_prompt, "You are a code reviewer.");
    assert!(!form.generating);

    // Move to permissions.
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Permissions);

    // Toggle a permission and save.
    assert_eq!(app.handle_key(key(KeyCode::Char(' '))), None);
    let form = app.agent_form().unwrap();
    assert!(!form.permissions[0].is_allow()); // toggled from allow to deny
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Done);

    // Saving produces an agent.
    let agent = app.take_agent_form().unwrap();
    assert_eq!(agent.name, "code-reviewer");
    assert_eq!(agent.description, "reviews pull requests");
    assert_eq!(agent.system_prompt, "You are a code reviewer.");
    assert_eq!(agent.model.as_deref(), Some("model-x"));
    assert_eq!(agent.provider, None);
    assert_eq!(agent.permissions.len(), 8);
    assert!(!agent.permissions[0].is_allow());
    assert!(app.agent_form().is_none());
}

#[test]
fn agent_form_cancel_removes_it() {
    let mut app = App::new("test");
    app.start_agent_form();
    assert!(app.agent_form().is_some());
    app.cancel_agent_form();
    assert!(app.agent_form().is_none());
}

#[test]
fn agent_form_rejects_invalid_name() {
    let mut app = App::new("test");
    app.start_agent_form();
    app.set_input("../escape");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Name);
    assert!(form.error.is_some());
}

#[test]
fn agent_form_rendered_in_terminal() {
    let mut app = App::new("test");
    app.start_agent_form();
    app.set_input("code-reviewer");
    app.handle_key(key(KeyCode::Enter));
    app.set_input("reviews code");
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Enter)); // blank model
    app.handle_key(key(KeyCode::Enter)); // blank provider
    app.set_agent_generated_prompt("Review carefully.");

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 80, 20).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("Create Agent"));
    assert!(rendered.contains("code-reviewer"));
    assert!(rendered.contains("reviews code"));
    assert!(rendered.contains("Review carefully."));
}

#[test]
fn agent_form_is_a_dedicated_screen_with_a_field_cursor() {
    let mut app = App::new("test");
    app.apply(Update::User("old chat message".to_string()));
    app.start_agent_form();
    for ch in "reviewer".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }

    let mut buffer = Vec::new();
    let cursor = draw(&mut buffer, &mut app, 80, 20).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    // The form replaces the chat instead of sitting on top of it.
    assert!(rendered.contains("Create Agent — Name"));
    assert!(rendered.contains("❯"));
    assert!(rendered.contains("reviewer"));
    assert!(!rendered.contains("old chat message"));
    assert!(!rendered.contains("thinking:ON"));
    assert!(!rendered.contains("Type a message…"));

    // Header row 0, top border 1, label 2, field 3; the `❯ ` prefix is two
    // columns after the box border, so the cursor follows the typed name.
    assert_eq!(
        cursor,
        Cursor {
            x: 12,
            y: 3,
            visible: true
        }
    );
}

#[test]
fn agent_form_description_accepts_shift_enter_newlines() {
    let mut app = App::new("test");
    app.start_agent_form();
    app.set_input("agent");
    app.handle_key(key(KeyCode::Enter)); // name -> description

    app.set_input("first line");
    assert_eq!(app.handle_key(shift(KeyCode::Enter)), None);
    for ch in "second line".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.agent_form().unwrap().step, AgentFormStep::Description);
    assert_eq!(app.input(), "first line\nsecond line");

    app.handle_key(key(KeyCode::Enter)); // description -> model
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Model);
    assert_eq!(form.description, "first line\nsecond line");
}

#[test]
fn agent_form_review_wraps_long_description_and_prompt() {
    let mut app = App::new("test");
    app.start_agent_form();
    app.set_input("agent");
    app.handle_key(key(KeyCode::Enter)); // name -> description

    let description = "This description is long enough that it must wrap across several rows inside \
         the review panel instead of being clipped at the right edge.";
    app.set_input(description);
    app.handle_key(key(KeyCode::Enter)); // description -> model
    app.handle_key(key(KeyCode::Enter)); // blank model -> provider
    app.handle_key(key(KeyCode::Enter)); // blank provider -> generate

    let prompt = "You are a careful reviewer. Inspect the diff, run the tests, and report every \
         problem you find in a concise list.\nEnd marker.";
    app.set_agent_generated_prompt(prompt);

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 60, 40).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    // The tails of both fields prove they were wrapped, not clipped. The final
    // prompt line starts after an explicit newline so it is not split mid-word.
    assert!(rendered.contains("right edge."));
    assert!(rendered.contains("End marker."));
}

#[test]
fn agent_form_review_owns_the_screen() {
    let mut app = App::new("test");
    app.start_agent_form();
    app.set_input("agent");
    app.handle_key(key(KeyCode::Enter)); // name -> description
    app.handle_key(key(KeyCode::Enter)); // blank description -> model
    app.handle_key(key(KeyCode::Enter)); // blank model -> provider
    app.handle_key(key(KeyCode::Enter)); // blank provider -> generate
    app.set_agent_generated_prompt("long prompt line\n".repeat(100));

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 60, 16).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    // The form owns the screen: its help row survives at the bottom and the
    // chat status line/input are gone.
    assert!(rendered.contains("Review everything."));
    assert!(rendered.contains("Create Agent — Review"));
    assert!(!rendered.contains("thinking:ON"));
    assert!(!rendered.contains("Type a message…"));
}

#[test]
fn agent_form_back_navigation_keeps_the_prompt_editable() {
    let mut app = App::new("test");
    app.start_agent_form();
    drive_form_to_generate(&mut app, "agent");
    app.set_agent_generated_prompt("generated prompt");
    app.handle_key(key(KeyCode::Enter)); // review -> permissions
    app.handle_key(key(KeyCode::Left)); // permissions -> review
    assert_eq!(app.agent_form().unwrap().step, AgentFormStep::Review);
    app.handle_key(key(KeyCode::Left)); // review -> generate
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Generate);
    assert_eq!(app.input(), "generated prompt");
}

#[test]
fn agent_form_default_permissions_are_basic_commands_with_an_ask_catch_all() {
    let mut app = App::new("test");
    app.start_agent_form();
    let form = app.agent_form().unwrap();

    // The agent-creation allowlist follows the session profile: version control
    // stays allowed, and builds/language runtimes are not pre-approved.
    assert!(
        form.permissions
            .iter()
            .any(|rule| rule.pattern == "git" && rule.is_allow())
    );
    assert!(
        form.permissions
            .iter()
            .any(|rule| { rule.pattern == "*" && rule.decision == permissions::Decision::Ask })
    );
    assert!(
        !form
            .permissions
            .iter()
            .any(|rule| rule.pattern.starts_with("cargo")),
        "cargo must not be pre-approved for a new agent"
    );
}

#[test]
fn agent_form_permissions_toggle_and_save() {
    let mut app = App::new("test");
    app.start_agent_form();
    drive_form_to_generate(&mut app, "agent");
    app.set_agent_generated_prompt("prompt");
    app.handle_key(key(KeyCode::Enter)); // review -> permissions

    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Permissions);
    assert!(!form.permissions.is_empty());

    // Move down and toggle.
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Char(' ')));
    let form = app.agent_form().unwrap();
    assert_eq!(form.permission_selected, 1);
    assert!(!form.permissions[1].is_allow());

    // Save.
    app.handle_key(key(KeyCode::Enter));
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Done);

    let agent = app.take_agent_form().unwrap();
    assert!(!agent.permissions[1].is_allow());
}

#[test]
fn agent_form_allow_all_clears_rules_and_toggles_back() {
    let mut app = App::new("test");
    app.start_agent_form();
    drive_form_to_generate(&mut app, "agent");
    app.set_agent_generated_prompt("prompt");
    app.handle_key(key(KeyCode::Enter)); // review -> permissions
    assert!(!app.agent_form().unwrap().permissions.is_empty());

    // "Allow all" stores no rules: the session policy then permits every tool.
    app.handle_key(key(KeyCode::Char('a')));
    let form = app.agent_form().unwrap();
    assert!(form.allow_all);
    assert!(form.permissions.is_empty());

    // Toggling it off restores the default allowlist.
    app.handle_key(key(KeyCode::Char('a')));
    let form = app.agent_form().unwrap();
    assert!(!form.allow_all);
    assert_eq!(form.permissions.len(), 8);

    app.handle_key(key(KeyCode::Char('a')));
    app.handle_key(key(KeyCode::Enter)); // permissions -> done
    let agent = app.take_agent_form().unwrap();
    assert!(agent.permissions.is_empty());
}

#[test]
fn agent_form_done_is_not_cancelled_by_a_stray_key() {
    // A second Enter can arrive in the same input batch as the one that
    // finished the form; it must not cancel the form before the caller saves.
    let mut app = App::new("test");
    app.start_agent_form();
    drive_form_to_generate(&mut app, "agent");
    app.set_agent_generated_prompt("prompt");
    app.handle_key(key(KeyCode::Enter)); // review -> permissions
    app.handle_key(key(KeyCode::Enter)); // permissions -> done

    let form = app.agent_form().expect("form should remain at Done");
    assert_eq!(form.step, AgentFormStep::Done);
    app.handle_key(key(KeyCode::Enter));
    assert!(app.agent_form().is_some());
    app.handle_key(key(KeyCode::Esc));
    assert!(app.agent_form().is_some());
    assert!(app.take_agent_form().is_some());
}

#[test]
fn agent_form_esc_cancels() {
    let mut app = App::new("test");
    app.start_agent_form();
    app.set_input("test-agent");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.handle_key(key(KeyCode::Esc)), None);
    assert!(app.agent_form().is_none());
}

#[test]
fn agent_form_needs_generation_flag() {
    let mut app = App::new("test");
    app.start_agent_form();
    assert!(!app.agent_form_needs_generation());

    drive_form_to_generate(&mut app, "name");
    assert!(app.agent_form_needs_generation());

    app.set_agent_generated_prompt("prompt");
    assert!(!app.agent_form_needs_generation());
}

// ------------------------------------------------------- `@` mention palette
