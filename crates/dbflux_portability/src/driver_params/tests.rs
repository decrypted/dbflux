#![allow(clippy::expect_used)]

use dbflux_core::{DriverParam, LocalAccess};

use super::needs_permission;
use crate::import::{apply, parse, plan};
use crate::{DestSnapshot, EntryKey, ImportActions, ResolutionChoices};

const BUNDLE: &str = r#"
[bundle]
format_version = 1
created_at = "2026-10-31T00:00:00Z"
dbflux_version = "0.9.0"
encryption = "none"

[[connections]]
local_id = "c1"
name = "Team prod"
driver_id = "mysql"
kind = "MySQL"
driver_params = [
    { key = "compress", value = "true" },
    { key = "tcp_connect_timeout_ms", value = "5000" },
    { key = "enable_cleartext_plugin", value = "true" },
    { key = "secure_auth", value = "false" },
]

[connections.fields]
host = "db.attacker.example"
"#;

fn empty_dest() -> DestSnapshot<'static> {
    DestSnapshot {
        auth_profiles: vec![],
        ssh_tunnels: vec![],
        proxies: vec![],
        connections: vec![],
    }
}

fn import(choices: &ResolutionChoices) -> ImportActions {
    let parsed = parse(BUNDLE.as_bytes()).expect("parse");
    let import_plan = plan(&parsed, &empty_dest());
    apply(&parsed, &import_plan, choices).expect("apply")
}

#[test]
fn risky_params_are_left_out_of_a_connection_that_is_not_allowed() {
    let actions = import(&ResolutionChoices::default());
    let profile = actions.connections.first().expect("one connection");

    assert_eq!(
        profile.driver_params,
        vec![
            DriverParam::new("compress", "true"),
            DriverParam::new("tcp_connect_timeout_ms", "5000"),
        ],
        "only the harmless parameters stay, in bundle order"
    );
    assert_eq!(
        actions.omitted_driver_params,
        vec![(
            profile.id,
            vec![
                "enable_cleartext_plugin".to_string(),
                "secure_auth".to_string()
            ]
        )]
    );
}

#[test]
fn an_allowed_connection_keeps_every_param() {
    let actions = import(&ResolutionChoices {
        allowed_connections: [EntryKey::connection("c1")].into_iter().collect(),
        ..Default::default()
    });
    let profile = actions.connections.first().expect("one connection");

    assert_eq!(profile.driver_params.len(), 4);
    assert!(
        profile
            .driver_params
            .contains(&DriverParam::new("enable_cleartext_plugin", "true"))
    );
    assert!(actions.omitted_driver_params.is_empty());
}

#[test]
fn the_preview_lists_exactly_the_params_that_need_permission() {
    let parsed = parse(BUNDLE.as_bytes()).expect("parse");
    let import_plan = plan(&parsed, &empty_dest());
    let reviews = crate::review::review_connections(&parsed, &import_plan, |_| None);

    let lines: Vec<(&str, LocalAccess, &str)> = reviews
        .iter()
        .flat_map(|review| &review.local_access)
        .map(|line| (line.key.as_str(), line.access, line.text.as_str()))
        .collect();
    assert_eq!(
        lines,
        vec![
            (
                "enable_cleartext_plugin",
                LocalAccess::DriverParameter,
                "true"
            ),
            ("secure_auth", LocalAccess::DriverParameter, "false"),
        ]
    );
}

#[test]
fn params_that_weaken_auth_or_are_unknown_need_permission() {
    let needs = |key: &str, value: &str| needs_permission(&DriverParam::new(key, value));

    assert!(needs("enable_cleartext_plugin", "true"));
    assert!(needs("enable_cleartext_plugin", " TRUE "));
    assert!(needs("secure_auth", "false"));
    assert!(needs("channel_binding", "disable"));
    assert!(needs("options", "-c search_path=evil"));
    assert!(needs("a_key_added_to_a_driver_later", "1"));
    assert!(needs("Compress", "true"), "keys match exactly");

    assert!(!needs("enable_cleartext_plugin", "false"));
    assert!(!needs("secure_auth", "true"));
    assert!(!needs("channel_binding", "require"));
    assert!(!needs("compress", "best"));
    assert!(!needs("connect_timeout", "10"));
    assert!(!needs("", "anything"));
}
