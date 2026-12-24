#[test]
fn a_denial_says_it_cannot_be_retried() {
    // The old text was "permission denied: bash ls", which reads like a
    // transient error. A model retried it four times in three seconds and the
    // burst tripped the provider's rate limit. The wording must now make it
    // unambiguous that the decision is final, because one retry is one paid
    // request.
    let text = crate::turn::denied_result(
        "read_file",
        "permission denied: read /etc/shadow",
        crate::turn::DenialCause::Target,
    );
    assert!(
        text.starts_with("[tool error: read_file] permission denied"),
        "{text}"
    );
    assert!(
        text.contains("not a transient failure"),
        "must not look transient: {text}"
    );
    assert!(text.contains("cannot succeed"), "{text}");
    // The reason survives, so the user and the model both still know what was
    // refused.
    assert!(text.contains("/etc/shadow"), "{text}");
}

#[test]
fn a_denied_bash_call_names_the_file_tools_instead() {
    // When the `bash` tool itself is what was refused, nothing about the shell
    // works, and the model has to be told what does.
    let text = crate::turn::denied_result(
        "bash",
        "permission denied: tool bash",
        crate::turn::DenialCause::Tool,
    );
    for tool in ["read_file", "read_lines", "grep", "list_dir", "find_files"] {
        assert!(text.contains(tool), "missing {tool}: {text}");
    }
    assert!(text.contains("Shell commands are denied"), "{text}");
    // Only `bash` gets this note; a denied `write_file` must not be told to use
    // `read_file`.
    let other = crate::turn::denied_result(
        "write_file",
        "permission denied: write /x",
        crate::turn::DenialCause::Target,
    );
    assert!(!other.contains("Shell commands"), "{other}");
}

#[test]
fn a_denied_program_does_not_claim_the_whole_shell_is_gone() {
    // Regression: `bash ls` was answered with "Shell commands are denied in this
    // session" while `cd`, `echo`, `cargo` and `python3` worked in that very
    // session. A live agent believed the shell was unavailable and tried to read
    // files with `list_dir`, which was also denied. Naming the program is the
    // only wording that lets the model pick a different program instead of
    // abandoning the shell.
    let denied = vec!["ls".to_string()];
    let text = crate::turn::denied_result(
        "bash",
        "permission denied: command ls",
        crate::turn::DenialCause::Programs(&denied),
    );
    assert!(text.contains("only these programs are denied"), "{text}");
    assert!(text.contains("ls"), "{text}");
    // The false claim that started this.
    assert!(!text.contains("Shell commands are denied"), "{text}");
    // Still final, still names a way forward.
    assert!(text.contains("not a transient failure"), "{text}");
    assert!(text.contains("read_file"), "{text}");
}

#[test]
fn a_repeated_denial_is_worded_differently_from_the_first() {
    // The first refusal explains the policy; a repeat only needs to say "I
    // already told you". Both are final, but the repeat is the one that used to
    // cost a request per loop.
    let denied = vec!["ls".to_string()];
    let first = crate::turn::denied_result(
        "bash",
        "permission denied: command ls",
        crate::turn::DenialCause::Programs(&denied),
    );
    let repeat = crate::turn::refused_result("bash", "already refused this turn");
    assert!(repeat.contains("already refused this turn"), "{repeat}");
    assert!(repeat.contains("not a transient failure"), "{repeat}");
    assert_ne!(first, repeat);
}

#[test]
fn a_denied_list_dir_path_explains_access_boundary() {
    let text = crate::turn::denied_result(
        "list_dir",
        "permission denied: read /mnt/my_drive/nghia/myenv/bin",
        crate::turn::DenialCause::Path,
    );
    assert!(text.contains("outside the paths available"), "{text}");
    assert!(!text.contains("Retry this list_dir call"), "{text}");
    assert!(text.contains("/mnt/my_drive/nghia/myenv/bin"), "{text}");
    // Credential paths remain denied and cannot prompt for broader access.
    let vault = crate::turn::denied_result(
        "read_file",
        "permission denied: read /home/user/.agents/credential/config.json",
        crate::turn::DenialCause::Path,
    );
    assert!(!vault.contains("outside the paths available"), "{vault}");
}
