//! Which driver parameters of a bundle need the user's permission.
//!
//! A bundle is a file anyone can write by hand, and some driver parameters
//! weaken how the password travels (for example MySQL's
//! `enable_cleartext_plugin`). Such a parameter is imported only for a
//! connection the user allowed; the preview lists it.

use dbflux_core::DriverParam;

/// Driver parameters a bundle may set without permission, with the values that
/// keep them harmless (`None`: any value). Everything else, including keys a
/// driver gains later, needs permission: an allowlist fails safe, a denylist of
/// risky keys would not. The importer has no driver registry, so the list is
/// keyed by parameter name across drivers; the names here mean the same
/// harmless thing wherever they occur.
const PLAIN_DRIVER_PARAMS: &[(&str, Option<&[&str]>)] = &[
    // MySQL / MariaDB
    ("compress", None),
    ("tcp_connect_timeout_ms", None),
    ("tcp_keepalive_time_ms", None),
    ("tcp_keepalive_probe_interval_secs", None),
    ("tcp_keepalive_probe_count", None),
    ("tcp_user_timeout_ms", None),
    ("stmt_cache_size", None),
    ("max_allowed_packet", None),
    ("secure_auth", Some(&["true"])),
    ("enable_cleartext_plugin", Some(&["false"])),
    // PostgreSQL. `options` is left out: it sets arbitrary server settings.
    ("application_name", None),
    ("connect_timeout", None),
    ("tcp_user_timeout", None),
    ("keepalives", None),
    ("keepalives_idle", None),
    ("keepalives_interval", None),
    ("keepalives_retries", None),
    ("target_session_attrs", None),
    ("channel_binding", Some(&["prefer", "require"])),
];

/// Whether a bundle's driver parameter is imported only for an allowed
/// connection: anything that can weaken authentication or transport security,
/// and any key not known to be harmless.
pub(crate) fn needs_permission(param: &DriverParam) -> bool {
    let key = param.key.trim();
    let value = param.value.trim();

    // A blank key is dropped by every driver, so it carries nothing.
    if key.is_empty() {
        return false;
    }

    match PLAIN_DRIVER_PARAMS.iter().find(|(plain, _)| *plain == key) {
        None => true,
        Some((_, None)) => false,
        Some((_, Some(safe_values))) => !safe_values
            .iter()
            .any(|safe| safe.eq_ignore_ascii_case(value)),
    }
}

/// Removes the parameters that need permission and returns their keys, sorted.
pub(crate) fn withhold(driver_params: &mut Vec<DriverParam>) -> Vec<String> {
    let mut withheld: Vec<String> = driver_params
        .iter()
        .filter(|param| needs_permission(param))
        .map(|param| param.key.trim().to_string())
        .collect();
    withheld.sort_unstable();
    withheld.dedup();

    driver_params.retain(|param| !needs_permission(param));
    withheld
}

#[cfg(test)]
mod tests;
