//! The negative tests that matter for administrative requests.
//!
//! Every case here is a refusal, because the feature's job is to say no by
//! default: a disabled feature, a delegated child, an operation the user did not
//! allow, and text that only looks like a package name. None of them needs a
//! terminal, a model or a real package manager.

use super::*;
use crate::admin::{
    ADMIN_TARGET_MAX_CHARS, ADMIN_TIMEOUT_DEFAULT_SECS, AdminCommand, COMMAND_ARG_MAX_CHARS,
    COMMAND_MAX_ARGS,
};
use serde_json::json;

fn args(operation: &str, target: &str, reason: &str) -> serde_json::Value {
    json!({ "operation": operation, "target": target, "reason": reason })
}

#[test]
fn a_well_formed_request_parses() {
    let request = AdminRequest::from_args(&args(
        "install_package",
        "libssl-dev",
        "The Rust build requires OpenSSL development headers.",
    ))
    .unwrap();
    assert_eq!(request.operation, AdminOperation::InstallPackage);
    assert_eq!(request.target, "libssl-dev");
    assert_eq!(request.summary(), "install system package libssl-dev");
}

#[test]
fn the_operation_spelling_is_lenient_but_not_invented() {
    assert_eq!(
        AdminOperation::parse("Restart-Service"),
        Some(AdminOperation::RestartService)
    );
    assert_eq!(
        AdminOperation::parse("  install package "),
        Some(AdminOperation::InstallPackage)
    );
    assert_eq!(AdminOperation::parse("run_as_root"), None);
    assert!(AdminRequest::from_args(&args("run_as_root", "nginx", "why not")).is_err());
}

#[test]
fn a_target_that_could_be_a_shell_command_is_refused() {
    // Spacing, separators and metacharacters are all out: the prompt must never
    // show text that reads as a command line, because the user is asked to trust
    // it with root.
    for bad in [
        "libssl-dev; rm -rf /",
        "$(id)",
        "`id`",
        "libssl dev",
        "libssl-dev\napt remove",
        "a\x1b[2Jb",
        "-rf",
        &"x".repeat(ADMIN_TARGET_MAX_CHARS + 1),
    ] {
        assert!(
            AdminRequest::validate_target(bad).is_err(),
            "{bad:?} must be refused"
        );
    }
}

#[test]
fn a_normal_package_or_service_name_is_accepted() {
    for good in [
        "libssl-dev",
        "python3-pip",
        "postgresql@14",
        "systemd-networkd.service",
        "ca-certificates",
    ] {
        assert!(
            AdminRequest::validate_target(good).is_ok(),
            "{good:?} must be accepted"
        );
    }
}

#[test]
fn an_empty_target_or_reason_is_an_error_the_model_can_fix() {
    assert!(AdminRequest::from_args(&args("install_package", "  ", "because")).is_err());
    let missing_reason = AdminRequest::from_args(&args("install_package", "libssl-dev", " "));
    assert!(missing_reason.is_err());
    assert!(missing_reason.unwrap_err().contains("reason"));
    // A missing operation is named, not defaulted: guessing one would prompt the
    // user for something the model did not ask.
    let missing = AdminRequest::from_args(&json!({ "target": "x", "reason": "y" }));
    assert!(missing.unwrap_err().contains("operation"));
}

#[test]
fn a_disabled_feature_and_a_subagent_both_refuse() {
    let disabled = AdminContext {
        enabled: false,
        is_subagent: false,
    };
    assert!(!disabled.can_request());
    assert!(disabled.refusal().unwrap().contains("disabled"));

    let child = AdminContext {
        enabled: true,
        is_subagent: true,
    };
    assert!(!child.can_request());
    assert!(child.refusal().unwrap().contains("sub-agent"));

    assert!(
        AdminContext {
            enabled: true,
            is_subagent: false,
        }
        .can_request()
    );
}

#[test]
fn the_settings_start_disabled_and_default_to_every_operation() {
    let settings = AdminSettings::default();
    assert!(!settings.is_enabled());
    assert_eq!(settings.operations(), AdminOperation::ALL.to_vec());
    assert_eq!(settings.timeout_secs(), ADMIN_TIMEOUT_DEFAULT_SECS);
}

#[test]
fn allowed_operations_narrow_what_may_be_asked_for() {
    let settings = AdminSettings {
        enabled: true,
        allowed_operations: vec!["restart_service".to_string()],
        ..AdminSettings::default()
    };
    assert!(settings.allows(AdminOperation::RestartService));
    assert!(!settings.allows(AdminOperation::InstallPackage));
    // An unknown name narrows to nothing rather than silently widening, and the
    // loader can report it.
    let settings = AdminSettings {
        enabled: true,
        allowed_operations: vec!["format_disk".to_string()],
        ..AdminSettings::default()
    };
    assert!(settings.operations().is_empty());
    assert_eq!(settings.unknown_operations(), vec!["format_disk"]);
    assert!(!settings.allows(AdminOperation::InstallPackage));
}

#[test]
fn the_timeout_is_clamped_so_a_typo_cannot_wait_forever() {
    let settings = AdminSettings {
        request_timeout_secs: 100_000,
        ..AdminSettings::default()
    };
    assert_eq!(settings.timeout_secs(), 3600);
    let settings = AdminSettings {
        request_timeout_secs: 0,
        ..AdminSettings::default()
    };
    assert_eq!(settings.timeout_secs(), 10);
}

#[test]
fn an_unknown_mode_is_reported_rather_than_guessed() {
    assert_eq!(AdminMode::parse("manual"), Some(AdminMode::Manual));
    assert_eq!(AdminMode::parse(""), Some(AdminMode::Manual));
    assert_eq!(AdminMode::parse("os-managed"), Some(AdminMode::OsManaged));
    // Both spellings of the same mode, and the name the wire uses.
    assert_eq!(AdminMode::parse("os_managed"), Some(AdminMode::OsManaged));
    assert_eq!(AdminMode::parse("managed"), Some(AdminMode::OsManaged));
    // A mode nobody implemented is not guessed into one that runs commands.
    assert_eq!(AdminMode::parse("automatic"), None);
    assert_eq!(AdminMode::as_str(AdminMode::OsManaged), "os-managed");
    // `sudo` keeps its old meaning: the fixed argv, not arbitrary commands.
    assert_eq!(AdminMode::parse("sudo"), Some(AdminMode::OsManaged));
    assert_eq!(AdminMode::parse("privileged"), Some(AdminMode::Privileged));
    assert_eq!(AdminMode::as_str(AdminMode::Privileged), "privileged");
}

#[test]
fn a_privileged_request_is_one_program_with_its_own_words() {
    let request = AdminRequest::from_command_args(&json!({
        "command": "apt-get",
        "args": ["install", "-y", "libssl-dev"],
        "reason": "The build needs OpenSSL development headers."
    }))
    .unwrap();
    assert_eq!(request.operation, AdminOperation::RunCommand);
    assert!(
        request.runs(),
        "this is the shape `r` runs, not one the user performs"
    );
    assert_eq!(request.target, "sudo -n apt-get install -y libssl-dev");
    assert_eq!(
        request.summary(),
        "run privileged command sudo -n apt-get install -y libssl-dev"
    );
    let command = request.command.as_ref().expect("argv");
    assert_eq!(command.line(), "apt-get install -y libssl-dev");
    // `args` is optional: `systemctl status` style calls need none.
    let bare = AdminRequest::from_command_args(&json!({
        "command": "uptime",
        "reason": "Check the load before restarting a service."
    }))
    .unwrap();
    assert!(bare.command.unwrap().args.is_empty());
}

#[test]
fn the_command_kind_cannot_be_asked_for_by_name() {
    // The quieter modes must not be a step towards the loud one: a model in
    // `manual` mode cannot ask for `run_command`, and an empty
    // `allowed_operations` does not include it.
    assert_eq!(AdminOperation::parse("run_command"), None);
    assert!(!AdminOperation::ALL.contains(&AdminOperation::RunCommand));
    assert!(
        !AdminOperation::ALL
            .into_iter()
            .any(|operation| operation.as_str() == "run_command")
    );
    // A manual-mode call that carries a command still fails on the operation.
    let smuggled = AdminRequest::from_args(&json!({
        "command": "apt-get",
        "args": ["install", "jq"],
        "reason": "why not"
    }));
    assert!(smuggled.unwrap_err().contains("operation"));
}

#[test]
fn a_privileged_command_cannot_carry_a_path_or_a_shell_word() {
    // A path would let the model pick which binary root runs, so the program is a
    // bare name and the host resolves it.
    for bad in [
        "/tmp/apt-get",
        "./apt-get",
        "../bin/sh",
        "-rf",
        "apt get",
        "apt-get; rm -rf /",
        "$(id)",
    ] {
        assert!(
            AdminCommand::validate_program(bad).is_err(),
            "{bad:?} must be refused as a program"
        );
    }
    let too_long = "x".repeat(crate::admin::COMMAND_PROGRAM_MAX_CHARS + 1);
    assert!(AdminCommand::validate_program(&too_long).is_err());
    for good in [
        "apt-get",
        "systemctl",
        "docker-compose",
        "npm",
        "update-ca-certificates",
    ] {
        assert!(
            AdminCommand::validate_program(good).is_ok(),
            "{good:?} must be accepted"
        );
    }
}

#[test]
fn argv_word_validation_is_about_control_characters_not_shell_syntax() {
    // There is no shell, so `;` and `|` are ordinary characters in an argument;
    // a newline or an escape sequence would reach the band and the audit trail.
    assert!(AdminCommand::validate_arg("a;b").is_ok());
    assert!(AdminCommand::validate_arg("--field=%s").is_ok());
    assert!(AdminCommand::validate_arg("").is_err());
    assert!(AdminCommand::validate_arg("a\nb").is_err());
    assert!(AdminCommand::validate_arg("a\u{1b}[2J").is_err());
    assert!(AdminCommand::validate_arg(&"x".repeat(COMMAND_ARG_MAX_CHARS + 1)).is_err());
    // Too many words to read on one band line.
    let words: Vec<String> = (0..COMMAND_MAX_ARGS + 1).map(|i| format!("a{i}")).collect();
    assert!(AdminCommand::validated("apt-get", &words).is_err());
}

#[test]
fn a_privileged_request_needs_a_program_and_a_reason() {
    let missing = AdminRequest::from_command_args(&json!({ "reason": "why" }));
    assert!(missing.unwrap_err().contains("command"));
    let missing = AdminRequest::from_command_args(&json!({ "command": "apt-get" }));
    assert!(missing.unwrap_err().contains("reason"));
    let wrong_type = AdminRequest::from_command_args(&json!({
        "command": "apt-get",
        "args": "install jq",
        "reason": "why"
    }));
    assert!(
        wrong_type.unwrap_err().contains("array"),
        "a command string must not be accepted as argv"
    );
}

#[test]
fn privileged_programs_are_an_allowlist_where_empty_means_none() {
    let settings = AdminSettings {
        enabled: true,
        mode: "privileged".to_string(),
        privileged_programs: vec!["apt-get".to_string(), " systemctl ".to_string()],
        ..AdminSettings::default()
    };
    assert!(settings.allows_program("apt-get"));
    assert!(settings.allows_program("systemctl"));
    assert!(!settings.allows_program("rm"));
    // Empty is "nothing", the opposite of `allowed_operations`, because here an
    // empty list would otherwise mean every program on the host.
    let empty = AdminSettings {
        enabled: true,
        mode: "privileged".to_string(),
        ..AdminSettings::default()
    };
    assert!(empty.programs().is_empty());
    assert!(!empty.allows_program("apt-get"));
    // An entry that is not a bare name narrows: it is reported and ignored.
    let typo = AdminSettings {
        enabled: true,
        mode: "privileged".to_string(),
        privileged_programs: vec!["/usr/bin/apt-get".to_string(), "apt-get".to_string()],
        ..AdminSettings::default()
    };
    assert_eq!(typo.unknown_programs(), vec!["/usr/bin/apt-get"]);
    assert_eq!(typo.programs(), vec!["apt-get"]);
}

#[test]
fn only_a_request_the_harness_runs_turns_r_into_an_approval() {
    // Manual: `r` means "I will do it", so the answer is not an outcome yet.
    assert_eq!(AdminReply::Review.outcome(false), None);
    // Privileged: `r` approves this one command line and the run follows.
    assert_eq!(
        AdminReply::Review.outcome(true),
        Some(AdminOutcome::UserApprovedRun)
    );
    assert_eq!(AdminReply::Denied.outcome(true), Some(AdminOutcome::Denied));
    assert_eq!(
        AdminReply::Cancelled.outcome(true),
        Some(AdminOutcome::Cancelled)
    );
    assert_eq!(
        AdminReply::Completed.outcome(false),
        Some(AdminOutcome::UserReportedCompleted)
    );
}

#[test]
fn a_privileged_run_is_audited_as_reviewed_and_verified_only_on_success() {
    // A person approved the argv, so the decision is `reviewed` — unlike
    // `os_managed`, where nobody did.
    assert_eq!(AdminOutcome::PrivilegedCompleted.decision(), "reviewed");
    assert_eq!(AdminOutcome::PrivilegedFailed.decision(), "reviewed");
    assert_eq!(
        AdminOutcome::as_str(AdminOutcome::PrivilegedCompleted),
        "privileged_completed"
    );
    assert!(AdminOutcome::PrivilegedCompleted.completed());
    assert!(!AdminOutcome::PrivilegedFailed.completed());
    assert!(AdminOutcome::PrivilegedCompleted.verified());
    assert!(!AdminOutcome::PrivilegedFailed.verified());
    // `os_managed` stays narrow: it means the argv came from the harness's table.
    assert!(!AdminOutcome::PrivilegedCompleted.os_managed());
    // An approval alone verifies nothing and is recorded as reviewed.
    assert!(!AdminOutcome::UserApprovedRun.verified());
    assert_eq!(AdminOutcome::UserApprovedRun.decision(), "reviewed");
}

#[test]
fn the_audit_decision_never_reads_as_an_approval() {
    // There is no `approved` spelling, on purpose: an administrative request is
    // reviewed, not granted, and the log must not look like a grant record.
    assert_eq!(AdminOutcome::UserReportedCompleted.decision(), "reviewed");
    assert_eq!(
        AdminOutcome::UserReportedCompleted.as_str(),
        "user_reported_completed"
    );
    assert_eq!(AdminOutcome::Denied.decision(), "denied");
    assert_eq!(AdminOutcome::Cancelled.decision(), "cancelled");
    assert_eq!(AdminOutcome::Unavailable.decision(), "denied");
    assert!(AdminOutcome::UserReportedCompleted.completed());
    assert!(!AdminOutcome::Denied.completed());
}

#[test]
fn an_os_managed_outcome_is_recorded_as_the_host_deciding() {
    // Not `reviewed`: nobody reviewed it, and the log must not make a policy
    // decision look like a person's approval.
    assert_eq!(AdminOutcome::OsManagedCompleted.decision(), "os_managed");
    assert_eq!(AdminOutcome::OsManagedFailed.decision(), "os_managed");
    assert_eq!(
        AdminOutcome::OsManagedCompleted.as_str(),
        "os_managed_completed"
    );
    assert_eq!(AdminOutcome::OsManagedFailed.as_str(), "os_managed_failed");
    assert!(AdminOutcome::OsManagedCompleted.completed());
    assert!(AdminOutcome::OsManagedCompleted.os_managed());
    assert!(!AdminOutcome::OsManagedFailed.completed());
    assert!(!AdminOutcome::UserReportedCompleted.os_managed());
}

#[test]
fn each_phase_only_accepts_its_own_keys() {
    // Reviewing: `r` and `n`. Waiting: `c` and `f`. A key that means nothing in
    // the phase is not a decision, so it cannot be mistaken for consent.
    assert_eq!(AdminReply::from_key('r', true), Some(AdminReply::Review));
    assert_eq!(AdminReply::from_key('c', true), None);
    assert_eq!(AdminReply::from_key('n', true), Some(AdminReply::Denied));
    assert_eq!(
        AdminReply::from_key('c', false),
        Some(AdminReply::Completed)
    );
    assert_eq!(AdminReply::from_key('f', false), Some(AdminReply::Failed));
    assert_eq!(AdminReply::from_key('r', false), None);
}
