//! Repository for UI runtime state in dbflux.db.
//!
//! Stores persisted UI layout preferences (collapse state, scroll positions).

use log::info;
use rusqlite::{Connection, params};

use crate::bootstrap::OwnedConnection;
use crate::error::StorageError;

/// The `st_ui_state` keys the app writes. They live here, next to the
/// table, so Settings → Reset clears exactly what the writers store.
pub mod keys {
    /// The main window's size, position and display.
    pub const MAIN_WINDOW_GEOMETRY: &str = "main_window_geometry";
    /// The modal cell editor's size and whether it was maximized.
    pub const CELL_EDITOR_GEOMETRY: &str = "cell_editor_geometry";
    /// Where new query tabs place their results (bottom or right).
    pub const QUERY_RESULTS_POSITION: &str = "query_results_position";
    /// Column layouts of table grids, one key per table under this prefix.
    /// The version lets a later layout format use new keys.
    pub const GRID_COLUMN_LAYOUT_PREFIX: &str = "grid_column_layout.v1";
    /// WHERE filters of table grids, one key per table under this prefix.
    pub const GRID_FILTER_HISTORY_PREFIX: &str = "grid_filter_history.v1";
    /// Queries of document collections, one key per collection.
    pub const COLLECTION_QUERY_HISTORY_PREFIX: &str = "collection_query_history.v1";
    /// The data grid export menu's choices.
    pub const GRID_EXPORT_OPTIONS: &str = "grid_export_options.v1";
    /// Profiles connected when the app last started quitting.
    pub const LAST_CONNECTED_PROFILES: &str = "last_connected_profiles";
}

const LAST_CONNECTED_PROFILES_KEY: &str = keys::LAST_CONNECTED_PROFILES;

/// Repository for app runtime state (UI layout, collapse preferences).
pub struct UiStateRepository {
    conn: OwnedConnection,
}

impl UiStateRepository {
    pub(crate) fn new(conn: OwnedConnection) -> Self {
        Self { conn }
    }

    fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Retrieves a state value by key.
    pub fn get(&self, key: &str) -> Result<Option<String>, StorageError> {
        let mut stmt = self
            .conn()
            .prepare("SELECT value_json FROM st_ui_state WHERE key = ?1")
            .map_err(|source| StorageError::Sqlite {
                path: "dbflux.db".into(),
                source,
            })?;

        match stmt.query_row([key], |row| row.get::<_, String>(0)) {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StorageError::Sqlite {
                path: "dbflux.db".into(),
                source: e,
            }),
        }
    }

    /// Sets or updates a state value.
    pub fn set(&self, key: &str, value_json: &str) -> Result<(), StorageError> {
        self.conn()
            .execute(
                r#"
                INSERT INTO st_ui_state (key, value_json, updated_at)
                VALUES (?1, ?2, datetime('now'))
                ON CONFLICT(key) DO UPDATE SET
                    value_json = excluded.value_json,
                    updated_at = datetime('now')
                "#,
                params![key, value_json],
            )
            .map_err(|source| StorageError::Sqlite {
                path: "dbflux.db".into(),
                source,
            })?;

        info!("Set runtime state: {}", key);
        Ok(())
    }

    /// Profiles that were connected when the app last started quitting.
    ///
    /// Returns an empty list when nothing was recorded yet. Ids that do not
    /// parse are skipped rather than failing the whole read.
    pub fn last_connected_profiles(&self) -> Result<Vec<uuid::Uuid>, StorageError> {
        let Some(value_json) = self.get(LAST_CONNECTED_PROFILES_KEY)? else {
            return Ok(Vec::new());
        };

        let ids: Vec<String> = serde_json::from_str(&value_json).map_err(|error| {
            StorageError::Data(format!("invalid {LAST_CONNECTED_PROFILES_KEY}: {error}"))
        })?;

        Ok(ids
            .iter()
            .filter_map(|id| uuid::Uuid::parse_str(id).ok())
            .collect())
    }

    /// Replaces the recorded set of profiles connected at quit.
    pub fn set_last_connected_profiles(
        &self,
        profile_ids: &[uuid::Uuid],
    ) -> Result<(), StorageError> {
        let ids: Vec<String> = profile_ids.iter().map(uuid::Uuid::to_string).collect();
        let value_json = serde_json::to_string(&ids).map_err(|error| {
            StorageError::Data(format!(
                "cannot encode {LAST_CONNECTED_PROFILES_KEY}: {error}"
            ))
        })?;

        self.set(LAST_CONNECTED_PROFILES_KEY, &value_json)
    }

    /// Deletes a state key.
    pub fn delete(&self, key: &str) -> Result<(), StorageError> {
        self.conn()
            .execute("DELETE FROM st_ui_state WHERE key = ?1", [key])
            .map_err(|source| StorageError::Sqlite {
                path: "dbflux.db".into(),
                source,
            })?;

        info!("Deleted runtime state: {}", key);
        Ok(())
    }

    /// Returns all state keys and values.
    pub fn all(&self) -> Result<Vec<(String, String)>, StorageError> {
        let mut stmt = self
            .conn()
            .prepare("SELECT key, value_json FROM st_ui_state ORDER BY key")
            .map_err(|source| StorageError::Sqlite {
                path: "dbflux.db".into(),
                source,
            })?;

        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|source| StorageError::Sqlite {
                path: "dbflux.db".into(),
                source,
            })?;

        let mut result = Vec::new();
        let mut last_err = None;
        for row in rows {
            match row {
                Ok(r) => result.push(r),
                Err(e) => last_err = Some(e),
            }
        }

        if let Some(e) = last_err {
            return Err(StorageError::Sqlite {
                path: "dbflux.db".into(),
                source: e,
            });
        }

        Ok(result)
    }

    /// Clears all runtime state (for reset).
    pub fn clear(&self) -> Result<(), StorageError> {
        self.conn()
            .execute("DELETE FROM st_ui_state", [])
            .map_err(|source| StorageError::Sqlite {
                path: "dbflux.db".into(),
                source,
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::MigrationRegistry;
    use crate::sqlite::open_database;
    use std::sync::Arc;

    fn temp_db(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "dbflux_repo_uistate_{}_{}",
            name,
            std::process::id()
        ));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "legacy discard; handle the Result with ?, log_err or report_error"
        )]
        let _ = std::fs::remove_file(&path);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "legacy discard; handle the Result with ?, log_err or report_error"
        )]
        let _ = std::fs::remove_file(path.with_extension("sqlite-wal"));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "legacy discard; handle the Result with ?, log_err or report_error"
        )]
        let _ = std::fs::remove_file(path.with_extension("sqlite-shm"));
        path
    }

    #[test]
    fn set_and_get() {
        let path = temp_db("set_get");
        let conn = open_database(&path).expect("should open");
        MigrationRegistry::new()
            .run_all(&conn)
            .expect("migration should run");
        #[allow(clippy::arc_with_non_send_sync)]
        let repo = UiStateRepository::new(Arc::new(conn));

        repo.set("ui_layout", r#"{"sidebar_collapsed":false}"#)
            .expect("should set");

        let got = repo
            .get("ui_layout")
            .expect("should get")
            .expect("should exist");
        assert!(got.contains("sidebar_collapsed"));

        repo.delete("ui_layout").expect("should delete");
        assert!(repo.get("ui_layout").expect("should get").is_none());
    }

    #[test]
    fn last_connected_profiles_round_trip() {
        let runtime = crate::bootstrap::StorageRuntime::in_memory().expect("runtime");
        let repo = runtime.ui_state();

        assert!(
            repo.last_connected_profiles()
                .expect("should read")
                .is_empty()
        );

        let first = uuid::Uuid::new_v4();
        let second = uuid::Uuid::new_v4();
        repo.set_last_connected_profiles(&[first, second])
            .expect("should save");

        let saved = repo.last_connected_profiles().expect("should read");
        assert_eq!(saved, vec![first, second]);

        repo.set_last_connected_profiles(&[])
            .expect("should save empty");
        assert!(
            repo.last_connected_profiles()
                .expect("should read")
                .is_empty()
        );
    }

    #[test]
    fn all_and_clear() {
        let path = temp_db("all_clear");
        let conn = open_database(&path).expect("should open");
        MigrationRegistry::new()
            .run_all(&conn)
            .expect("migration should run");
        #[allow(clippy::arc_with_non_send_sync)]
        let repo = UiStateRepository::new(Arc::new(conn));

        repo.set("key1", r#"{"a":1}"#).expect("set");
        repo.set("key2", r#"{"b":2}"#).expect("set");

        let all = repo.all().expect("should get all");
        assert_eq!(all.len(), 2);

        repo.clear().expect("should clear");
        assert_eq!(repo.all().expect("should get").len(), 0);
    }
}
