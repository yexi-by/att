pub mod repo;

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use rusqlite::{Connection, OpenFlags};
use serde_json::json;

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

static ACTIVE_RUNS: OnceLock<Mutex<HashMap<PathBuf, Vec<i64>>>> = OnceLock::new();

fn active_runs_registry() -> &'static Mutex<HashMap<PathBuf, Vec<i64>>> {
    ACTIVE_RUNS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn canonical_db_key(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    });
    #[cfg(windows)]
    {
        PathBuf::from(resolved.to_string_lossy().to_lowercase())
    }
    #[cfg(not(windows))]
    {
        resolved
    }
}

pub(crate) fn record_active_run(db_path: &Path, run_id: i64) {
    let key = canonical_db_key(db_path);
    if let Ok(mut map) = active_runs_registry().lock() {
        let entry = map.entry(key).or_default();
        if !entry.contains(&run_id) {
            entry.push(run_id);
        }
    }
}

pub(crate) fn clear_active_run(db_path: &Path, run_id: i64) {
    let key = canonical_db_key(db_path);
    if let Ok(mut map) = active_runs_registry().lock()
        && let Some(ids) = map.get_mut(&key)
    {
        ids.retain(|&id| id != run_id);
        if ids.is_empty() {
            map.remove(&key);
        }
    }
}

pub(crate) fn clear_all_active_runs_for(db_path: &Path) {
    let key = canonical_db_key(db_path);
    if let Ok(mut map) = active_runs_registry().lock() {
        map.remove(&key);
    }
}

pub fn take_active_runs(db_path: &Path) -> Vec<i64> {
    let key = canonical_db_key(db_path);
    if let Ok(mut map) = active_runs_registry().lock() {
        map.remove(&key).unwrap_or_default()
    } else {
        Vec::new()
    }
}

pub fn lock_path_for(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

/// 轻量跨进程排他项目锁（基于 `<db_path>.lock` 与 OS 文件锁；进程退出时由系统自动释放）。
#[derive(Debug)]
pub struct ProjectLock {
    path: PathBuf,
    file: File,
}

impl ProjectLock {
    pub fn try_acquire(db_path: &Path) -> AttResult<Self> {
        let lock_path = lock_path_for(db_path);
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|err| {
                AttError::fatal(
                    "project_lock_error",
                    format!("failed to open lock file `{}`: {err}", lock_path.display()),
                )
            })?;

        match file.try_lock() {
            Ok(()) => Ok(Self {
                path: lock_path,
                file,
            }),
            Err(std::fs::TryLockError::WouldBlock) => Err(AttError::fatal_with_details(
                "project_locked",
                format!(
                    "project database `{}` is locked by another ATT write process (lock file: `{}`); wait for it to finish and retry",
                    db_path.display(),
                    lock_path.display()
                ),
                json!({
                    "db_path": db_path.to_string_lossy(),
                    "lock_path": lock_path.to_string_lossy(),
                }),
            )),
            Err(std::fs::TryLockError::Error(err)) => Err(AttError::fatal(
                "project_lock_error",
                format!("failed to acquire lock `{}`: {err}", lock_path.display()),
            )),
        }
    }

    pub fn lock_path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ProjectLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[derive(Debug)]
pub struct Database {
    conn: Connection,
    path: PathBuf,
}

impl Database {
    /// 打开已有的 ATT 2.0 数据库，或创建并初始化一个新数据库。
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
        Ok(Self {
            conn,
            path: path.to_path_buf(),
        })
    }

    /// 打开已存在且已初始化的 ATT 2.0 数据库，不创建新文件。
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

        Ok(Self {
            conn,
            path: path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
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
