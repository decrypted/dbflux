use super::*;
use crate::DuckDbDriver;
use dbflux_core::{ConnectionProfile, DbConfig, DbDriver, RowIdentity, RowPatch};

fn connect() -> Box<dyn Connection> {
    DuckDbDriver::new()
        .connect(&ConnectionProfile::new("duck", DbConfig::default_duckdb()))
        .unwrap()
}

/// DuckDB prepares what it is given and executes every statement but the
/// last while doing so, so a plain `explain` of two statements would run
/// the first prefixed and the second for real.
#[test]
fn plan_only_explain_runs_nothing() {
    let connection = connect();
    connection
        .execute(&QueryRequest::new(
            "CREATE TABLE explain_write AS SELECT * FROM range(2) t(id)",
        ))
        .unwrap();
    let rows = |connection: &dyn Connection| {
        connection
            .execute(&QueryRequest::new("SELECT id FROM explain_write"))
            .unwrap()
            .rows
            .len()
    };

    let plan = dbflux_core::explain_plan_only(
        connection.as_ref(),
        &QueryRequest::new("SELECT id FROM explain_write"),
    )
    .unwrap();
    assert!(!plan.rows.is_empty());
    assert_eq!(rows(connection.as_ref()), 2);

    for statement in [
        "DELETE FROM explain_write",
        "SELECT 1; DELETE FROM explain_write",
        "ANALYZE DELETE FROM explain_write",
        "(ANALYZE) DELETE FROM explain_write",
    ] {
        assert!(
            dbflux_core::explain_plan_only(connection.as_ref(), &QueryRequest::new(statement),)
                .is_err(),
            "{statement}"
        );
        assert_eq!(rows(connection.as_ref()), 2, "{statement}");
    }
}

/// The version probe must stay byte-for-byte identical while the trait
/// default moves to `Result`. DuckDB runs locally, no server needed.
#[test]
fn version_query_matches_the_driver_contract() {
    let connection = connect();
    assert_eq!(
        connection
            .version_query()
            .expect("DuckDB has a version query"),
        "SELECT version()"
    );
}

#[test]
fn executes_multiple_statements_and_maps_types() {
    let connection = connect();
    let result = connection
        .execute(&QueryRequest::new(
            "CREATE TABLE t (id INTEGER, price DECIMAL(10,2), ts TIMESTAMP, tags VARCHAR[], meta STRUCT(k VARCHAR));
             INSERT INTO t VALUES (1, 9.99, TIMESTAMP '2026-01-02 03:04:05', ['a', 'b'], {'k': 'v'});
             SELECT * FROM t",
        ))
        .unwrap();

    let kinds: Vec<_> = result.columns.iter().map(|column| column.kind).collect();
    assert_eq!(
        kinds,
        [
            ColumnKind::Integer,
            ColumnKind::Float,
            ColumnKind::Timestamp,
            ColumnKind::Unknown,
            ColumnKind::Unknown
        ]
    );
    let row = &result.rows[0];
    assert_eq!(row[0], Value::Int(1));
    assert_eq!(row[1], Value::Decimal("9.99".into()));
    assert!(
        matches!(&row[2], Value::DateTime(ts) if ts.to_rfc3339() == "2026-01-02T03:04:05+00:00")
    );
    assert_eq!(
        row[3],
        Value::Array(vec![Value::Text("a".into()), Value::Text("b".into())])
    );
    assert!(
        matches!(&row[4], Value::Document(fields) if fields.get("k") == Some(&Value::Text("v".into())))
    );
}

#[test]
fn fetch_dependents_lists_foreign_key_children() {
    let connection = connect();
    connection
        .execute(&QueryRequest::new(
            "CREATE TABLE parent (id INTEGER PRIMARY KEY);
             CREATE TABLE child (id INTEGER, parent_id INTEGER REFERENCES parent(id));
             CREATE TABLE unrelated (id INTEGER);
             CREATE VIEW parent_view AS SELECT * FROM parent",
        ))
        .unwrap();

    let dependents = connection
        .fetch_dependents("memory", Some("main"), "parent")
        .unwrap();

    assert_eq!(
        dependents,
        vec![dbflux_core::RelationRef {
            kind: dbflux_core::RelationKind::ForeignKeyChild,
            qualified_name: "main.child".to_string(),
        }]
    );
    assert_eq!(
        connection.fetch_dependents("", None, "parent").unwrap(),
        dependents,
        "an empty database reads the active catalog, as table_details does"
    );
    assert!(
        connection
            .fetch_dependents("memory", Some("main"), "unrelated")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn row_limit_truncates_the_result() {
    let connection = connect();
    let mut request = QueryRequest::new("SELECT * FROM range(10)");
    request.limit = Some(3);
    let result = connection.execute(&request).unwrap();
    assert_eq!(result.rows.len(), 3);
    assert!(result.rows_truncated());
}

#[test]
fn lists_catalogs_tables_and_primary_keys() {
    let connection = connect();
    connection
        .execute(&QueryRequest::new(
            "CREATE SCHEMA sales;
             CREATE TABLE sales.customers (id INTEGER PRIMARY KEY);
             CREATE TABLE sales.orders (id INTEGER PRIMARY KEY, note VARCHAR NOT NULL DEFAULT 'x',
                 customer INTEGER REFERENCES sales.customers(id), qty INTEGER CHECK (qty > 0),
                 code VARCHAR UNIQUE);
             CREATE INDEX orders_qty ON sales.orders(qty);
             CREATE VIEW sales.v AS SELECT 1",
        ))
        .unwrap();

    let catalog = connection.active_database().unwrap();
    assert!(
        connection
            .list_databases()
            .unwrap()
            .iter()
            .any(|database| database.name == catalog && database.is_current)
    );

    let schema = connection.schema_for_database(&catalog).unwrap();
    assert_eq!(schema.name, catalog);
    assert_eq!(schema.tables[1].name, "orders");
    assert_eq!(schema.tables[1].schema.as_deref(), Some("sales"));
    assert_eq!(schema.views[0].name, "v");

    let details = connection
        .table_details(&catalog, Some("sales"), "orders")
        .unwrap();
    let columns = details.columns.unwrap();
    assert!(columns[0].is_primary_key);
    assert!(!columns[1].nullable);
    assert_eq!(columns[1].default_value.as_deref(), Some("'x'"));

    let foreign_keys = details.foreign_keys.unwrap();
    assert_eq!(foreign_keys[0].columns, ["customer"]);
    assert_eq!(foreign_keys[0].referenced_table, "customers");
    assert_eq!(foreign_keys[0].referenced_columns, ["id"]);

    let constraints = details.constraints.unwrap();
    assert!(constraints.iter().any(|constraint| {
        constraint.kind == ConstraintKind::Check
            && constraint.check_clause.as_deref() == Some("(qty > 0)")
    }));
    assert!(constraints.iter().any(|constraint| {
        constraint.kind == ConstraintKind::Unique && constraint.columns == ["code"]
    }));

    let Some(IndexData::Relational(indexes)) = details.indexes else {
        panic!("relational indexes expected");
    };
    assert!(
        indexes
            .iter()
            .any(|index| index.is_primary && index.columns == ["id"])
    );
    assert!(indexes.iter().any(|index| {
        index.name == "orders_qty" && !index.is_unique && index.columns == ["qty"]
    }));

    let schema_indexes = connection.schema_indexes(&catalog, Some("sales")).unwrap();
    assert!(schema_indexes.iter().any(|index| {
        index.table_name == "customers" && index.is_primary && index.columns == ["id"]
    }));
    assert!(
        schema_indexes
            .iter()
            .any(|index| index.table_name == "orders" && index.name == "orders_qty")
    );
    let schema_foreign_keys = connection
        .schema_foreign_keys(&catalog, Some("sales"))
        .unwrap();
    assert_eq!(schema_foreign_keys.len(), 1);
    assert_eq!(schema_foreign_keys[0].table_name, "orders");
    assert_eq!(schema_foreign_keys[0].referenced_table, "customers");
}

/// `execute` runs in the active catalog whatever the request names, which for
/// a saved chart would be a silent read of another catalog's table.
#[test]
fn an_unattended_run_reads_the_catalog_it_names_and_leaves_the_active_one() {
    let connection = connect();
    connection
        .execute(&QueryRequest::new(
            "ATTACH ':memory:' AS other; CREATE TABLE t AS SELECT 'main' AS src; \
             CREATE TABLE other.t AS SELECT 'other' AS src",
        ))
        .unwrap();
    let active = connection.active_database();

    let cancel = dbflux_core::CancelToken::new();
    let result = connection
        .execute_unattended(
            &QueryRequest::new("SELECT src FROM t").with_database(Some("other".to_string())),
            &cancel,
        )
        .unwrap();
    assert_eq!(result.rows, vec![vec![Value::Text("other".to_string())]]);

    assert_eq!(connection.active_database(), active);
    let root = connection
        .execute(&QueryRequest::new("SELECT src FROM t"))
        .unwrap();
    assert_eq!(root.rows, vec![vec![Value::Text("main".to_string())]]);

    let missing = connection.execute_unattended(
        &QueryRequest::new("SELECT src FROM t").with_database(Some("gone".to_string())),
        &cancel,
    );
    assert!(missing.is_err_and(|error| error.to_string().contains("gone")));
}

/// Cancelling a chart stops the chart. The root's `cancel_active` would also
/// interrupt the editor's session.
#[test]
fn cancelling_an_unattended_run_stops_it_and_leaves_a_session_running() {
    let connection: std::sync::Arc<dyn Connection> = connect().into();
    let long = "SELECT count(*) FROM range(100000000000) a";

    let session = connection
        .execution_session_factory()
        .unwrap()
        .open()
        .unwrap();
    let console = {
        let session = session.connection();
        std::thread::spawn(move || {
            session.execute(&QueryRequest::new("SELECT count(*) FROM range(1500000000)"))
        })
    };

    let cancel = dbflux_core::CancelToken::new();
    let chart = {
        let (connection, cancel) = (connection.clone(), cancel.clone());
        std::thread::spawn(move || connection.execute_unattended(&QueryRequest::new(long), &cancel))
    };

    std::thread::sleep(std::time::Duration::from_millis(100));
    let started = std::time::Instant::now();
    cancel.cancel();
    assert!(chart.join().unwrap().is_err(), "the chart stopped");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));

    assert!(
        console.join().unwrap().is_ok(),
        "the console's statement went on"
    );
    assert!(connection.unattended_runs_apart());

    let already = dbflux_core::CancelToken::new();
    already.cancel();
    assert!(matches!(
        connection.execute_unattended(&QueryRequest::new("SELECT 1"), &already),
        Err(DbError::Cancelled)
    ));
}

#[test]
fn sessions_keep_transactions_apart_from_the_root_connection() {
    let connection = connect();
    connection
        .execute(&QueryRequest::new("CREATE TABLE t AS SELECT 1 AS id"))
        .unwrap();

    let factory = connection.execution_session_factory().unwrap();
    let session = factory.open().unwrap();
    session
        .connection()
        .execute(&QueryRequest::new("BEGIN; INSERT INTO t VALUES (2)"))
        .unwrap();

    // The root connection is outside the session's transaction.
    let count = connection
        .execute(&read_only("SELECT count(*) FROM t"))
        .unwrap();
    assert_eq!(count.rows, vec![vec![Value::Int(1)]]);

    assert!(session.finish_operation().is_err());
    assert!(session.is_closed());
    let count = connection
        .execute(&QueryRequest::new("SELECT count(*) FROM t"))
        .unwrap();
    assert_eq!(count.rows, vec![vec![Value::Int(1)]]);

    let idle = factory.open().unwrap();
    idle.finish_operation().unwrap();
}

#[test]
fn row_crud_returns_the_changed_row() {
    let connection = connect();
    connection
        .execute(&QueryRequest::new(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, name VARCHAR)",
        ))
        .unwrap();

    let inserted = connection
        .insert_row(&RowInsert::new(
            "items".into(),
            None,
            vec!["id".into(), "name".into()],
            vec![Value::Int(1), Value::Text("one".into())],
        ))
        .unwrap();
    assert_eq!(
        inserted.returning_row,
        Some(vec![Value::Int(1), Value::Text("one".into())])
    );

    // DuckDB refuses `UPDATE ... RETURNING` on a row a foreign key references.
    connection
        .execute(&QueryRequest::new(
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, item INTEGER REFERENCES items(id));
             INSERT INTO orders VALUES (10, 1)",
        ))
        .unwrap();
    let identity = RowIdentity::new(vec!["id".into()], vec![Value::Int(1)]);
    let updated = connection
        .update_row(&RowPatch::new(
            identity.clone(),
            "items".into(),
            None,
            vec![("name".into(), Value::Text("uno".into()))],
        ))
        .unwrap();
    assert_eq!(updated.affected_rows, 1);
    assert_eq!(
        updated.returning_row,
        Some(vec![Value::Int(1), Value::Text("uno".into())])
    );

    // Inside a transaction the caller opened, the update joins it.
    connection
        .execute(&QueryRequest::new("BEGIN TRANSACTION"))
        .unwrap();
    connection
        .update_row(&RowPatch::new(
            identity.clone(),
            "items".into(),
            None,
            vec![("name".into(), Value::Text("eins".into()))],
        ))
        .unwrap();
    connection.execute(&QueryRequest::new("ROLLBACK")).unwrap();
    let name = connection
        .execute(&QueryRequest::new("SELECT name FROM items WHERE id = 1"))
        .unwrap();
    assert_eq!(name.rows, vec![vec![Value::Text("uno".into())]]);

    connection
        .execute(&QueryRequest::new("DELETE FROM orders"))
        .unwrap();

    let deleted = connection
        .delete_row(&RowDelete::new(identity, "items".into(), None))
        .unwrap();
    assert_eq!(deleted.affected_rows, 1);
}

#[test]
fn cancel_interrupts_a_running_query() {
    let connection: Arc<dyn Connection> = Arc::from(connect());
    let handle = connection.cancel_handle();
    let worker = std::thread::spawn({
        let connection = connection.clone();
        move || {
            connection.execute(&QueryRequest::new(
                "SELECT count(*) FROM range(10000000000) a",
            ))
        }
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    handle.cancel().unwrap();
    assert!(matches!(worker.join().unwrap(), Err(DbError::Cancelled)));
}

#[test]
fn cancel_on_the_root_interrupts_session_queries() {
    let connection: Arc<dyn Connection> = Arc::from(connect());
    let factory = connection.execution_session_factory().unwrap();
    let busy = factory.open().unwrap();
    let idle = factory.open().unwrap();

    let worker = std::thread::spawn({
        let busy = busy.connection();
        move || {
            busy.execute(&QueryRequest::new(
                "SELECT count(*) FROM range(10000000000) a",
            ))
        }
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    connection.cancel_handle().cancel().unwrap();
    assert!(matches!(worker.join().unwrap(), Err(DbError::Cancelled)));

    let after = idle
        .connection()
        .execute(&QueryRequest::new("SELECT 1"))
        .unwrap();
    assert_eq!(after.rows, vec![vec![Value::Int(1)]]);
}

#[test]
fn reals_and_intervals_read_as_written() {
    let connection = connect();
    let row = connection
        .execute(&QueryRequest::new(
            "SELECT 2.71::REAL, INTERVAL 90 SECONDS, INTERVAL '1 year 2 months 1 day', \
             INTERVAL '1.5 seconds', INTERVAL 0 SECONDS",
        ))
        .unwrap()
        .rows
        .remove(0);
    assert_eq!(
        row,
        vec![
            Value::Float(2.71),
            Value::Text("00:01:30".into()),
            Value::Text("1 year 2 months 1 day".into()),
            Value::Text("00:00:01.500000".into()),
            Value::Text("00:00:00".into()),
        ]
    );
}

#[test]
fn read_only_syntax_errors_name_the_error() {
    let Err(DbError::NotSupported(message)) = connect().execute(&read_only("SELEC 1")) else {
        panic!("a syntax error is refused");
    };
    assert!(message.contains("syntax error"), "{message}");
}

fn read_only(sql: &str) -> QueryRequest {
    let mut request = QueryRequest::new(sql);
    request.read_only = dbflux_core::ReadOnlyEnforcement::Required;
    request
}

#[test]
fn read_only_requests_run_selects_and_refuse_writes() {
    let connection = connect();
    connection
        .execute(&QueryRequest::new("CREATE TABLE t AS SELECT 1 AS id"))
        .unwrap();

    let result = connection
        .execute(&read_only("SELECT * FROM t; FROM t"))
        .unwrap();
    assert_eq!(result.rows, vec![vec![Value::Int(1)]]);

    assert_eq!(
        connection
            .execute(&read_only("SELECT count(*) FROM range(3), duckdb_tables()"))
            .unwrap()
            .rows
            .len(),
        1
    );

    for sql in [
        "INSERT INTO t VALUES (2)",
        "SELECT 1; INSERT INTO t VALUES (2)",
        "COMMIT; INSERT INTO t VALUES (2)",
        "SELECT * FROM read_text('/etc/hostname')",
        "SELECT (SELECT count(*) FROM read_csv('data.csv'))",
        "FROM 'data.parquet'",
        "SELECT * FROM t, 's3://bucket/x'",
    ] {
        assert!(
            matches!(
                connection.execute(&read_only(sql)),
                Err(DbError::NotSupported(_))
            ),
            "{sql}"
        );
    }

    let count = connection
        .execute(&QueryRequest::new("SELECT count(*) FROM t"))
        .unwrap();
    assert_eq!(count.rows, vec![vec![Value::Int(1)]]);

    connection.execute(&QueryRequest::new("BEGIN")).unwrap();
    assert!(matches!(
        connection.execute(&read_only("SELECT 1")),
        Err(DbError::NotSupported(_))
    ));
}

#[test]
fn explain_never_executes_the_explained_statement() {
    let connection = connect();
    connection
        .execute(&QueryRequest::new("CREATE TABLE t AS SELECT 1 AS id"))
        .unwrap();

    let explain = |query: &str| {
        connection.explain(&dbflux_core::ExplainRequest {
            query: Some(query.to_string()),
            ..dbflux_core::ExplainRequest::new(dbflux_core::TableRef::new("t"))
        })
    };

    for query in [
        "ANALYZE DELETE FROM t",
        "DELETE FROM t",
        "ANALYZE INSERT INTO t VALUES (2)",
    ] {
        assert!(
            matches!(explain(query), Err(DbError::NotSupported(_))),
            "{query}"
        );
    }

    let count = connection
        .execute(&QueryRequest::new("SELECT count(*) FROM t"))
        .unwrap();
    assert_eq!(count.rows, vec![vec![Value::Int(1)]]);

    assert!(explain("SELECT * FROM t").is_ok());
}

#[test]
fn schema_refresh_sees_catalogs_attached_from_the_editor() {
    let connection = connect();
    connection
        .execute(&QueryRequest::new("ATTACH ':memory:' AS other; USE other"))
        .unwrap();

    let structure = connection.schema().unwrap().structure;
    let dbflux_core::DataStructure::Relational(schema) = structure else {
        panic!("relational schema expected");
    };
    assert_eq!(schema.current_database.as_deref(), Some("other"));
    assert!(schema.schemas.is_empty() && schema.tables.is_empty());
    assert_eq!(
        connection.schema_snapshot_authority(),
        dbflux_core::SchemaSnapshotAuthority::EnumerationOnly
    );
    assert!(
        schema
            .databases
            .iter()
            .any(|database| database.name == "other" && database.is_current)
    );
}
