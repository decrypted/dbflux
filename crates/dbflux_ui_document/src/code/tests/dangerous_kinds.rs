//! What the editor asks before a run whose text calls for several dangerous
//! kinds, on the shapes SQL Server runs a write behind.

use crate::code::{CodeDocument, ExecutionOrigin};
use dbflux_components::controls::InputPosition;
use dbflux_components::theme;
use dbflux_core::{
    Connection, ConnectionProfile, DangerousQueryKind, DbConfig, DbKind, QueryLanguage,
    WritePrivilege,
};
use dbflux_storage::bootstrap::StorageRuntime;
use dbflux_test_support::FakeDriver;
use dbflux_ui_base::AppStateEntity;
use dbflux_ui_base::modals::test_host::host_modal;
use dbflux_ui_base::toast::{ToastGlobal, ToastHost};
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use std::sync::Arc;

fn memory_profile() -> ConnectionProfile {
    ConnectionProfile::new(
        "dangerous-kinds",
        DbConfig::SQLite {
            path: ":memory:".into(),
            connection_id: None,
        },
    )
}

/// A SQL document on `connection` holding `content`, with its cursor at the
/// start of the buffer.
fn open_on<'a>(
    cx: &'a mut TestAppContext,
    profile: ConnectionProfile,
    connection: Arc<dyn Connection>,
    content: &str,
) -> (
    Entity<CodeDocument>,
    Entity<ToastHost>,
    &'a mut VisualTestContext,
) {
    cx.update(theme::init);
    cx.update(dbflux_ui_base::keymap::init_keymap);
    let toasts = cx.update(|cx| {
        let host = cx.new(|_| ToastHost::new());
        cx.set_global(ToastGlobal { host: host.clone() });
        host
    });
    let app_state = cx.new(|_| {
        AppStateEntity::new_with_storage_runtime(
            StorageRuntime::in_memory().expect("in-memory storage"),
        )
        .expect("app state")
    });

    let profile_id = profile.id;
    cx.update(|cx| {
        app_state.update(cx, |app, _| {
            app.apply_connect_profile(
                profile,
                connection,
                None,
                None,
                false,
                WritePrivilege::Unknown,
            );
        });
    });

    let content = content.to_string();
    let (document, _outside, window) = host_modal(cx, move |window, cx| {
        let mut document =
            CodeDocument::new_with_language(app_state, None, QueryLanguage::Sql, window, cx);
        document.connection_id = Some(profile_id);
        document.set_content(&content, window, cx);
        document.editor.input_state.update(cx, |state, cx| {
            state.set_cursor_position(InputPosition::new(0, 0), window, cx);
        });
        document
    });
    window.run_until_parked();

    (document, toasts, window)
}

fn sql_server(profile: &ConnectionProfile) -> (FakeDriver, Arc<dyn Connection>) {
    let driver = FakeDriver::new(DbKind::SqlServer)
        .with_language_service(&dbflux_driver_mssql::TSqlLanguageService);
    let connection = driver.connect_arc(profile).expect("fake connection");
    (driver, connection)
}

fn settle(window: &mut VisualTestContext) {
    for _ in 0..3 {
        window.run_until_parked();
        window.update(|window, _| window.refresh());
    }
    window.run_until_parked();
}

fn run(window: &mut VisualTestContext, document: &Entity<CodeDocument>) {
    window.update(|window, cx| {
        document.update(cx, |document, cx| document.run_query(window, cx));
    });
    settle(window);
}

fn pending_kind(
    window: &mut VisualTestContext,
    document: &Entity<CodeDocument>,
) -> Option<DangerousQueryKind> {
    window.update(|_, cx| {
        document
            .read(cx)
            .pending
            .dangerous_query
            .as_ref()
            .and_then(|pending| pending.kind)
    })
}

fn sent(driver: &FakeDriver) -> Vec<String> {
    driver
        .stats()
        .executed_requests
        .iter()
        .map(|request| request.sql.clone())
        .collect()
}

/// The shape SQL Server runs a write behind, on a read-only profile, with the
/// driver's own service, as the real connection has it.
#[gpui::test]
fn a_read_only_sql_server_profile_refuses_a_write_behind_a_read_keyword(cx: &mut TestAppContext) {
    let mut profile = memory_profile();
    profile.read_only_flag = true;
    let (driver, connection) = sql_server(&profile);
    let (document, toasts, window) = open_on(
        cx,
        profile,
        connection,
        "DESCRIBE x DELETE FROM t WHERE id = 1",
    );

    run(window, &document);

    assert!(sent(&driver).is_empty());
    assert_eq!(
        window.update(|_, cx| toasts.read(cx).last_toast_title()),
        Some(dbflux_i18n::t!(
            "document.code.execution.toast.read_only_profile"
        ))
    );
}

/// A writable profile has only the confirmation in front of this shape: Run
/// stops at it, Run anyway sends the text, "Don't ask again" holds for the
/// session.
#[gpui::test]
fn a_writable_sql_server_profile_asks_before_a_write_behind_a_read(cx: &mut TestAppContext) {
    const HIDDEN: &str = "SELECT 1 DELETE FROM t WHERE id = 1";

    let profile = memory_profile();
    let (driver, connection) = sql_server(&profile);
    let (document, _toasts, window) = open_on(cx, profile, connection, HIDDEN);
    let hidden_delete = DangerousQueryKind::WriteBehindRead {
        word: Some("DELETE"),
    };

    run(window, &document);
    assert!(sent(&driver).is_empty(), "stops at the confirmation");
    assert_eq!(pending_kind(window, &document), Some(hidden_delete));

    window.update(|window, cx| {
        document.update(cx, |document, cx| {
            document.confirm_dangerous_query(true, window, cx);
        });
    });
    settle(window);
    assert_eq!(sent(&driver), vec![HIDDEN]);
    assert_eq!(pending_kind(window, &document), None);

    run(window, &document);
    assert_eq!(
        pending_kind(window, &document),
        None,
        "\"Don't ask again\" holds"
    );
    assert_eq!(sent(&driver), vec![HIDDEN, HIDDEN]);
}

/// A `DROP` behind a write stops at the confirmation too.
#[gpui::test]
fn a_writable_sql_server_profile_asks_before_a_drop_behind_a_write(cx: &mut TestAppContext) {
    const BATCH: &str = "DELETE FROM t WHERE id = 1 DROP TABLE u";

    let profile = memory_profile();
    let (driver, connection) = sql_server(&profile);
    let (document, _toasts, window) = open_on(cx, profile, connection, BATCH);

    run(window, &document);

    assert!(sent(&driver).is_empty(), "stops at the confirmation");
    assert_eq!(
        pending_kind(window, &document),
        Some(DangerousQueryKind::Drop)
    );
}

/// "Don't ask again" on a kind that routine scripts earn must not hide what else
/// a later batch does.
#[gpui::test]
fn silencing_one_kind_does_not_silence_the_others(cx: &mut TestAppContext) {
    use DangerousQueryKind::{DeleteNoWhere, Drop, Script};

    let profile = memory_profile();
    let (_driver, connection) = sql_server(&profile);
    let (document, _toasts, window) = open_on(cx, profile, connection, "SELECT 1");

    let run_text = |window: &mut VisualTestContext, sql: &str| {
        window.update(|window, cx| {
            document.update(cx, |document, cx| {
                document.run_query_text(ExecutionOrigin::User, sql.to_string(), false, window, cx);
            });
        });
        settle(window);
        pending_kind(window, &document)
    };
    let answer = |window: &mut VisualTestContext, dont_ask_again: bool| {
        window.update(|window, cx| {
            document.update(cx, |document, cx| {
                if dont_ask_again {
                    document.confirm_dangerous_query(true, window, cx);
                } else {
                    document.cancel_dangerous_query(window, cx);
                }
            });
        });
        settle(window);
    };

    assert_eq!(
        run_text(window, "SELECT a INTO #w FROM orders WHERE id = 1"),
        Some(DangerousQueryKind::WriteBehindRead { word: Some("INTO") })
    );
    answer(window, true);
    assert_eq!(
        run_text(window, "SELECT a INTO #x FROM orders WHERE id = 1"),
        None
    );

    assert_eq!(
        run_text(
            window,
            "WITH d AS (SELECT id FROM orders GROUP BY id HAVING COUNT(*) > 1) DELETE FROM orders"
        ),
        Some(DeleteNoWhere)
    );
    answer(window, false);
    assert_eq!(
        run_text(window, "SELECT COUNT(*) FROM t; DROP TABLE t"),
        Some(Drop)
    );
    answer(window, false);

    assert_eq!(
        run_text(
            window,
            "IF OBJECT_ID('tempdb..#t') IS NOT NULL DROP TABLE #t"
        ),
        Some(Drop)
    );
    answer(window, true);
    assert_eq!(
        run_text(window, "DROP TABLE IF EXISTS #stage; DELETE FROM orders"),
        Some(Script)
    );
    answer(window, false);
    assert_eq!(
        run_text(window, "SELECT COUNT(*) FROM t; DROP TABLE t"),
        Some(Script)
    );
    answer(window, true);

    // All of its kinds are silenced now, each by its own "Don't ask again".
    assert_eq!(
        run_text(window, "SELECT COUNT(*) FROM t; DROP TABLE t"),
        None
    );
}

#[gpui::test]
fn a_sql_server_read_and_a_plain_delete_ask_as_they_did(cx: &mut TestAppContext) {
    for sql in [
        "SELECT TOP 1 * FROM t WITH (NOLOCK)",
        "DELETE FROM t WHERE id = 1",
    ] {
        let profile = memory_profile();
        let (driver, connection) = sql_server(&profile);
        let (document, _toasts, window) = open_on(cx, profile, connection, sql);

        run(window, &document);

        assert_eq!(pending_kind(window, &document), None);
        assert_eq!(sent(&driver), vec![sql]);
    }
}
