//! The negative tests that matter for administrative requests.
//!
//! Every case here is a refusal, because the feature's job is to say no by
//! default: a disabled feature, a delegated child, an operation the user did not
//! allow, and text that only looks like a package name. None of them needs a
//! terminal, a model or a real package manager.

use super::*;
use crate::admin::{ADMIN_TARGET_MAX_CHARS, ADMIN_TIMEOUT_DEFAULT_SECS};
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
	assert_eq!(AdminOperation::parse("  install package "), Some(AdminOperation::InstallPackage));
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
	for good in ["libssl-dev", "python3-pip", "postgresql@14", "systemd-networkd.service", "ca-certificates"] {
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
}

#[test]
fn the_audit_decision_never_reads_as_an_approval() {
	// There is no `approved` spelling, on purpose: an administrative request is
	// reviewed, not granted, and the log must not look like a grant record.
	assert_eq!(AdminOutcome::UserReportedCompleted.decision(), "reviewed");
	assert_eq!(AdminOutcome::UserReportedCompleted.as_str(), "user_reported_completed");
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
	assert_eq!(AdminOutcome::OsManagedCompleted.as_str(), "os_managed_completed");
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
	assert_eq!(AdminReply::from_key('c', false), Some(AdminReply::Completed));
	assert_eq!(AdminReply::from_key('f', false), Some(AdminReply::Failed));
	assert_eq!(AdminReply::from_key('r', false), None);
}
