pub mod repo;

use std::path::Path;

use rusqlite::{Connection, OpenFlags};

use crate::error::{AttError, AttResult};

pub const SCHEMA_SQL: &str = include_str!("schema.sql");

const EXPECTED_TABLES: [&str; 6] = [
    "groups",
    "projects",
    "resources",
    "scopes",
    "translation_runs",
    "units",
];

#[derive(Debug)]
pub struct Database {
    conn: Connection,
}

impl Database {
    /// Open an existing ATT 2.0 database or create and initialize a brand-new one.
    pub fn open_or_create(path: &Path) -> AttResult<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let conn = Connection::open(path)?;
        apply_connection_pragmas(&conn)?;

        let user_version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let table_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'",
            [],
            |row| row.get(0),
        )?;

        if table_count == 0 && user_version == 0 {
            conn.execute_batch(SCHEMA_SQL)?;
        }

        validate_schema_v2(&conn)?;
        Ok(Self { conn })
    }

    /// Open an existing initialized ATT 2.0 database without creating a new file.
    pub fn open_existing(path: &Path) -> AttResult<Self> {
        if !path.is_file() {
            return Err(AttError::fatal(
                "db_not_found",
                format!("database not found: {}", path.display()),
            ));
        }

        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        apply_connection_pragmas(&conn)?;
        validate_schema_v2(&conn)?;

        let project_count: i64 =
            conn.query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0))?;
        if project_count != 1 {
            return Err(AttError::fatal(
                "project_not_initialized",
                format!(
                    "database `{}` does not contain an initialized ATT 2.0 project",
                    path.display()
                ),
            ));
        }

        Ok(Self { conn })
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }
}

fn apply_connection_pragmas(conn: &Connection) -> AttResult<()> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;",
    )?;
    Ok(())
}

fn validate_schema_v2(conn: &Connection) -> AttResult<()> {
    let user_version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if user_version != 2 {
        return Err(AttError::fatal(
            "invalid_schema",
            format!(
                "invalid database user_version `{user_version}`; expected ATT 2.0 schema (user_version = 2)"
            ),
        ));
    }

    let mut stmt =
        conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?;
    let tables: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;

    let expected: Vec<&str> = EXPECTED_TABLES.to_vec();
    let actual: Vec<&str> = tables.iter().map(String::as_str).collect();
    if actual != expected {
        return Err(AttError::fatal(
            "invalid_schema",
            format!(
                "database table set mismatch: expected {:?}, found {:?}",
                expected, actual
            ),
        ));
    }

    let fk_enabled: i64 = conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
    if fk_enabled != 1 {
        return Err(AttError::fatal(
            "invalid_schema",
            "SQLite foreign_keys pragma is not enabled",
        ));
    }

    let project_count: i64 =
        conn.query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0))?;
    if project_count > 1 {
        return Err(AttError::fatal(
            "invalid_schema",
            format!("expected at most 1 row in `projects`, found {project_count}"),
        ));
    }
    if project_count == 1 {
        let schema_version: i64 =
            conn.query_row("SELECT schema_version FROM projects LIMIT 1", [], |row| {
                row.get(0)
            })?;
        if schema_version != 2 {
            return Err(AttError::fatal(
                "invalid_schema",
                format!("expected projects.schema_version = 2, found {schema_version}"),
            ));
        }
    }

    Ok(())
}
