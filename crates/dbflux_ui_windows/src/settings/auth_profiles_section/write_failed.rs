//! Messages of an auth profile save whose file write failed.

/// Builds the user-visible message for a `Failed` save outcome.
pub(super) fn auth_profiles_write_failed_message(label: &str, reason: &str) -> String {
    dbflux_i18n::t!(
        "settings.auth_profiles.write_failed_message",
        label = label,
        reason = reason
    )
}

/// Builds the user-visible message for a `Failed` save outcome of a
/// two-file edit whose first file was written.
pub(super) fn auth_profiles_partial_write_failed_message(
    written_label: &str,
    failed_label: &str,
    reason: &str,
) -> String {
    dbflux_i18n::t!(
        "settings.auth_profiles.partial_write_failed_message",
        written_label = written_label,
        failed_label = failed_label,
        reason = reason
    )
}

#[cfg(test)]
mod tests {
    use super::{auth_profiles_partial_write_failed_message, auth_profiles_write_failed_message};

    #[test]
    fn auth_profiles_write_failed_messages_name_files_and_reason() {
        let single = auth_profiles_write_failed_message("FAKE_TARGET_A", "FAKE_REASON");
        assert!(single.contains("FAKE_TARGET_A") && single.contains("FAKE_REASON"));
        assert!(!single.contains("settings.auth_profiles"));

        let partial = auth_profiles_partial_write_failed_message(
            "FAKE_TARGET_A",
            "FAKE_TARGET_B",
            "FAKE_REASON",
        );
        assert!(partial.contains("FAKE_TARGET_A"));
        assert!(partial.contains("FAKE_TARGET_B"));
        assert!(partial.contains("FAKE_REASON"));
        assert!(!partial.contains("settings.auth_profiles"));
    }
}
