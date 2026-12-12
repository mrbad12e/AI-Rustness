use super::*;

use permissions::admin::{AdminOperation, AdminSettings};

/// The `[administration]` settings, installed once at startup from the **user's**
/// `~/.agents/config.toml`.
///
/// A process-wide handle for the same reason `disabled_tools` is one: the turn
/// loop, the tool catalog and `/admin` must agree, and `execute_tool`'s
/// signature stays stable. Never set from the project file — that file may
/// narrow access, not grant it.
static ADMIN: OnceLock<AdminSettings> = OnceLock::new();

/// Installs the settings. The first call wins; a second is a no-op.
pub fn set_admin_settings(settings: AdminSettings) -> bool {
	ADMIN.set(settings).is_ok()
}

/// The settings in effect. Disabled until the binary installs the user's own.
pub fn admin_settings() -> &'static AdminSettings {
	ADMIN.get_or_init(AdminSettings::default)
}

/// Whether the user enabled administrative requests.
pub fn admin_enabled() -> bool {
	admin_settings().enabled
}

/// Renders one administrative request for the transcript and the audit log.
///
/// A fixed key=value line rather than prose, because the model reads it back and
/// must be able to tell "the user did it" from "the user refused" without
/// interpreting a sentence.
pub fn admin_result(
	operation: AdminOperation,
	target: &str,
	outcome: permissions::admin::AdminOutcome,
) -> String {
	format!(
		"operation={} target={} status={} verified=false",
		operation.as_str(),
		target,
		outcome.as_str()
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn administration_is_off_interactively_until_the_user_turns_it_on() {
		// The `OnceLock` takes the first set only, so this asserts the default the
		// process observes when nothing was installed: no operations in effect
		// until it is enabled, and an `AdminSettings` that never enables itself.
		let mut settings = AdminSettings::default();
		assert!(!settings.is_enabled());
		settings.enabled = true;
		assert_eq!(settings.operations(), AdminOperation::ALL.to_vec());
		assert_eq!(
			settings.timeout_secs(),
			permissions::admin::ADMIN_TIMEOUT_DEFAULT_SECS
		);
		// The process-wide value starts disabled even if the local one was edited.
		assert_eq!(admin_settings(), &AdminSettings::default());
	}

	#[test]
	fn a_result_line_names_the_status_and_says_it_is_unverified() {
		let text = admin_result(
			AdminOperation::InstallPackage,
			"libssl-dev",
			permissions::admin::AdminOutcome::UserReportedCompleted,
		);
		assert_eq!(
			text,
			"operation=install_package target=libssl-dev status=user_reported_completed verified=false"
		);
	}
}
