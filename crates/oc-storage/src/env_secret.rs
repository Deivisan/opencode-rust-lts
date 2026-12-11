//! Write-only environment secrets (`core/src/env-secret/sql.ts`, 2.5.1 #68325): rows of the `env_secret`
//! table. The value column is storage-private by contract: list/upsert results carry it for the core
//! service's internal use (resolve/redact), and nothing here is ever serialized to a client.

use rusqlite::{params, OptionalExtension, Row as SqlRow};

use crate::db::Database;

/// One `env_secret` row. `scope` is `"global"` or `"project"`; `scope_key` is `"global"` or
/// `"project:<project_id>"`, the unique key together with `name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvSecretRow {
    pub id: String,
    pub name: String,
    pub scope: String,
    pub scope_key: String,
    pub project_id: Option<String>,
    pub value: String,
    pub time_created: i64,
    pub time_updated: i64,
}

const COLUMNS: &str = "id, name, scope, scope_key, project_id, value, time_created, time_updated";

fn from_row(r: &SqlRow) -> rusqlite::Result<EnvSecretRow> {
    Ok(EnvSecretRow {
        id: r.get(0)?,
        name: r.get(1)?,
        scope: r.get(2)?,
        scope_key: r.get(3)?,
        project_id: r.get(4)?,
        value: r.get(5)?,
        time_created: r.get(6)?,
        time_updated: r.get(7)?,
    })
}

/// The `scope_key` of a secret (`env-secret.ts scopeKey`): `"global"`, or `"project:<project_id>"`.
pub fn scope_key(scope: &str, project_id: Option<&str>) -> String {
    match project_id {
        Some(project_id) if scope == "project" => format!("project:{project_id}"),
        _ => "global".to_string(),
    }
}

impl Database {
    /// Inserts a secret, or rotates the one at (`scope_key`, `name`) keeping its id and `time_created`
    /// (`ON CONFLICT (scope_key, name) DO UPDATE`), and returns the stored row.
    pub fn env_secret_upsert(&self, row: &EnvSecretRow) -> anyhow::Result<EnvSecretRow> {
        Ok(self.with(|c| {
            c.query_row(
                &format!(
                    "INSERT INTO env_secret ({COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (scope_key, name) DO UPDATE SET value = excluded.value, time_updated = excluded.time_updated \
                     RETURNING {COLUMNS}"
                ),
                params![row.id, row.name, row.scope, row.scope_key, row.project_id, row.value, row.time_created, row.time_updated],
                from_row,
            )
        })?)
    }

    /// The secret at (`scope_key`, `name`), if any (`EnvSecret.set`'s previous-value read).
    pub fn env_secret_get(&self, scope_key: &str, name: &str) -> anyhow::Result<Option<EnvSecretRow>> {
        Ok(self.with(|c| {
            c.query_row(&format!("SELECT {COLUMNS} FROM env_secret WHERE scope_key = ? AND name = ?"), params![scope_key, name], from_row)
                .optional()
        })?)
    }

    /// Lists secrets ordered by name, scope, then creation time (`EnvSecret.list`'s order), filtered like
    /// upstream's `listCondition`: a `scope` filter narrows to that scope (project rows of `project_id`
    /// when both are given, every project's rows when only the scope is), and `project_id` alone lists the
    /// globals beside that project's rows. Neither lists everything.
    pub fn env_secret_list(&self, scope: Option<&str>, project_id: Option<&str>) -> anyhow::Result<Vec<EnvSecretRow>> {
        let (condition, params_vec): (String, Vec<rusqlite::types::Value>) = match (scope, project_id) {
            (Some("global"), _) => ("scope = ?1".to_string(), vec!["global".to_string().into()]),
            (Some("project"), Some(project_id)) => (
                "scope = ?1 AND project_id = ?2".to_string(),
                vec!["project".to_string().into(), project_id.to_string().into()],
            ),
            (Some("project"), None) => ("scope = ?1".to_string(), vec!["project".to_string().into()]),
            (None, Some(project_id)) => (
                "(scope = 'global' AND project_id IS NULL) OR (scope = 'project' AND project_id = ?1)".to_string(),
                vec![project_id.to_string().into()],
            ),
            (None, None) => ("1 = 1".to_string(), Vec::new()),
            // An unknown scope matches nothing here; the service rejects it before storage.
            (Some(_), _) => ("1 = 0".to_string(), Vec::new()),
        };
        Ok(self.with(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {COLUMNS} FROM env_secret WHERE {condition} ORDER BY name ASC, scope ASC, time_created ASC"
            ))?;
            let rows: rusqlite::Result<Vec<EnvSecretRow>> = stmt.query_map(rusqlite::params_from_iter(params_vec), from_row)?.collect();
            rows
        })?)
    }

    /// Deletes the secret at (`scope_key`, `name`) and returns its row, used to retire the value for redaction.
    pub fn env_secret_remove(&self, scope_key: &str, name: &str) -> anyhow::Result<Option<EnvSecretRow>> {
        Ok(self.with(|c| {
            c.query_row(
                &format!("DELETE FROM env_secret WHERE scope_key = ? AND name = ? RETURNING {COLUMNS}"),
                params![scope_key, name],
                from_row,
            )
            .optional()
        })?)
    }

    /// Deletes the secret with this id and returns its row, used to retire the value for redaction.
    pub fn env_secret_remove_by_id(&self, id: &str) -> anyhow::Result<Option<EnvSecretRow>> {
        Ok(self.with(|c| {
            c.query_row(&format!("DELETE FROM env_secret WHERE id = ? RETURNING {COLUMNS}"), params![id], from_row)
                .optional()
        })?)
    }

    /// The rows the core service's resolve reads for a project: every global secret beside the project's
    /// own, values included. The service lets the project rows overwrite the globals by name.
    pub fn env_secret_resolve_rows(&self, project_id: &str) -> anyhow::Result<Vec<EnvSecretRow>> {
        Ok(self.with(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {COLUMNS} FROM env_secret WHERE (scope = 'global' AND project_id IS NULL) OR (scope = 'project' AND project_id = ?) \
                 ORDER BY name ASC, scope ASC, time_created ASC"
            ))?;
            let rows: rusqlite::Result<Vec<EnvSecretRow>> = stmt.query_map([project_id], from_row)?.collect();
            rows
        })?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(db: &Database, id: &str) {
        db.with(|c| {
            c.execute(
                "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES (?, '/tmp/x', 0, 0, '[]')",
                [id],
            )
        })
        .unwrap();
    }

    fn row(id: &str, name: &str, scope: &str, project_id: Option<&str>, value: &str, at: i64) -> EnvSecretRow {
        EnvSecretRow {
            id: id.into(),
            name: name.into(),
            scope: scope.into(),
            scope_key: scope_key(scope, project_id),
            project_id: project_id.map(str::to_string),
            value: value.into(),
            time_created: at,
            time_updated: at,
        }
    }

    #[test]
    fn upsert_preserves_the_id_and_the_unique_scope_key_name_pair() {
        let db = Database::memory().unwrap();
        project(&db, "prj_1");
        let first = db.env_secret_upsert(&row("sec_1", "API_KEY", "global", None, "value-one", 10)).unwrap();
        assert_eq!(first.id, "sec_1");
        let rotated = db.env_secret_upsert(&row("sec_2", "API_KEY", "global", None, "value-two", 20)).unwrap();
        assert_eq!(rotated.id, "sec_1", "rotation keeps the stored id");
        assert_eq!(rotated.value, "value-two");
        assert_eq!((rotated.time_created, rotated.time_updated), (10, 20));

        // The same name under another scope_key is a different secret.
        let scoped = db.env_secret_upsert(&row("sec_3", "API_KEY", "project", Some("prj_1"), "value-three", 30)).unwrap();
        assert_eq!(scoped.id, "sec_3");
        assert_eq!(db.env_secret_list(None, None).unwrap().len(), 2);

        // The unique index rejects a second row for the same (scope_key, name) written directly.
        let clash = db.with(|c| {
            c.execute(
                "INSERT INTO env_secret (id, name, scope, scope_key, project_id, value, time_created, time_updated) \
                 VALUES ('sec_4', 'API_KEY', 'global', 'global', NULL, 'x', 1, 1)",
                [],
            )
        });
        assert!(clash.is_err());
    }

    #[test]
    fn list_filters_by_scope_and_project_in_upstream_order() {
        let db = Database::memory().unwrap();
        project(&db, "prj_1");
        project(&db, "prj_2");
        db.env_secret_upsert(&row("sec_1", "B_KEY", "global", None, "b-global", 30)).unwrap();
        db.env_secret_upsert(&row("sec_2", "A_KEY", "project", Some("prj_1"), "a-prj1", 20)).unwrap();
        db.env_secret_upsert(&row("sec_3", "A_KEY", "global", None, "a-global", 10)).unwrap();
        db.env_secret_upsert(&row("sec_4", "A_KEY", "project", Some("prj_2"), "a-prj2", 40)).unwrap();

        let ids = |rows: Vec<EnvSecretRow>| rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        // Name, then scope ("global" < "project"), then time_created.
        assert_eq!(ids(db.env_secret_list(None, None).unwrap()), ["sec_3", "sec_2", "sec_4", "sec_1"]);
        assert_eq!(ids(db.env_secret_list(Some("global"), None).unwrap()), ["sec_3", "sec_1"]);
        assert_eq!(ids(db.env_secret_list(Some("project"), Some("prj_1")).unwrap()), ["sec_2"]);
        assert_eq!(ids(db.env_secret_list(Some("project"), None).unwrap()), ["sec_2", "sec_4"]);
        assert_eq!(ids(db.env_secret_list(None, Some("prj_1")).unwrap()), ["sec_3", "sec_2", "sec_1"]);
    }

    #[test]
    fn remove_by_id_and_by_scope_key_return_the_deleted_row() {
        let db = Database::memory().unwrap();
        project(&db, "prj_1");
        db.env_secret_upsert(&row("sec_1", "API_KEY", "global", None, "value-one", 10)).unwrap();
        db.env_secret_upsert(&row("sec_2", "API_KEY", "project", Some("prj_1"), "value-two", 20)).unwrap();

        let removed = db.env_secret_remove_by_id("sec_1").unwrap().unwrap();
        assert_eq!(removed.value, "value-one");
        assert!(db.env_secret_remove_by_id("sec_1").unwrap().is_none());

        let removed = db.env_secret_remove("project:prj_1", "API_KEY").unwrap().unwrap();
        assert_eq!(removed.id, "sec_2");
        assert!(db.env_secret_list(None, None).unwrap().is_empty());
    }

    #[test]
    fn resolve_rows_hold_the_globals_beside_the_projects_own() {
        let db = Database::memory().unwrap();
        project(&db, "prj_1");
        project(&db, "prj_2");
        db.env_secret_upsert(&row("sec_1", "SHARED", "global", None, "global-value", 10)).unwrap();
        db.env_secret_upsert(&row("sec_2", "SHARED", "project", Some("prj_1"), "project-value", 20)).unwrap();
        db.env_secret_upsert(&row("sec_3", "OTHER", "project", Some("prj_2"), "other-value", 30)).unwrap();

        let rows = db.env_secret_resolve_rows("prj_1").unwrap();
        assert_eq!(
            rows.iter().map(|r| (r.name.as_str(), r.value.as_str())).collect::<Vec<_>>(),
            [("SHARED", "global-value"), ("SHARED", "project-value")]
        );
    }

    #[test]
    fn deleting_a_project_cascades_to_its_secrets() {
        let db = Database::memory().unwrap();
        project(&db, "prj_1");
        db.env_secret_upsert(&row("sec_1", "GLOBAL_KEY", "global", None, "global-value", 10)).unwrap();
        db.env_secret_upsert(&row("sec_2", "PROJECT_KEY", "project", Some("prj_1"), "project-value", 10)).unwrap();
        db.with(|c| c.execute("DELETE FROM project WHERE id = 'prj_1'", [])).unwrap();
        let left = db.env_secret_list(None, None).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].name, "GLOBAL_KEY");
    }
}
