use super::*;

#[test]
fn bash_description_states_that_cd_does_not_persist() {
    // 295 of 366 recorded bash calls started with `cd <dir> && ...`, because the
    // model assumed a `cd` carried over to the file tools. The schema is the only
    // place the model is guaranteed to read, so the rule has to live there.
    let bash = tools()
        .iter()
        .find(|spec| spec.name == "bash")
        .expect("bash tool spec");
    let description = bash.description.to_lowercase();
    assert!(description.contains("fresh shell"), "{}", bash.description);
    assert!(description.contains("cd"), "{}", bash.description);
}

#[test]
fn read_lines_description_names_the_shell_commands_it_replaces() {
    let read_lines = tools()
        .iter()
        .find(|spec| spec.name == "read_lines")
        .expect("read_lines tool spec");
    assert!(
        read_lines.description.contains("sed -n"),
        "{}",
        read_lines.description
    );
}
