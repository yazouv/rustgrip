//! Live database sessions: one small pool for introspection plus one dedicated
//! connection per session for the console, so `USE`, `SET`, transactions and
//! temp tables behave like in a real terminal session.

use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use futures_util::TryStreamExt;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::mysql::{
    MySqlConnectOptions, MySqlConnection, MySqlPool, MySqlPoolOptions, MySqlQueryResult, MySqlRow, MySqlSslMode,
};
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPool, PgPoolOptions, PgQueryResult, PgRow, PgSslMode};
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteConnection, SqlitePool, SqlitePoolOptions, SqliteQueryResult, SqliteRow,
};
use sqlx::{AssertSqlSafe, Column, Database, Either, Executor, Row, TypeInfo};
use tokio::sync::Mutex;

use crate::config::{ConnectionConfig, DbKind, SslMode};
use crate::error::{Error, Result};
use crate::tunnel::Tunnel;

#[path = "transfer.rs"]
pub mod transfer;
#[path = "tx.rs"]
pub mod tx;

#[path = "datacmp.rs"]
pub mod datacmp;
#[path = "ddl.rs"]
pub mod ddl;
#[path = "explain.rs"]
pub mod explain;
#[cfg(test)]
#[path = "my_live_tests.rs"]
mod my_live_tests;
#[path = "paging.rs"]
pub mod paging;
#[path = "params.rs"]
pub mod params;
#[cfg(test)]
#[path = "pg_live_tests.rs"]
mod pg_live_tests;
#[path = "rebuild.rs"]
pub mod rebuild;
#[path = "result_source.rs"]
pub mod result_source;
#[path = "sqlite_cli.rs"]
pub mod sqlite_cli;
#[path = "sqlite_ssh.rs"]
pub mod sqlite_ssh;
#[cfg(test)]
#[path = "sqlite_ssh_live_tests.rs"]
mod sqlite_ssh_live_tests;

/// Rows kept per result set. The rest is drained but not sent to the UI.
const MAX_ROWS: usize = 10_000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnMeta {
    pub name: String,
    pub type_name: String,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StatementResult {
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<Value>>,
    pub rows_affected: u64,
    pub truncated: bool,
    pub elapsed_ms: f64,
    /// Set when the console query paused on this result: more rows can be fetched with it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<u64>,
    /// Where each column comes from, as the driver reports it.
    #[serde(skip)]
    pub origins: Vec<result_source::Origin>,
    /// The table the result can be edited in, if it can.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<result_source::ResultSource>,
    /// Why it can't be edited (results with columns only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only: Option<result_source::ReadOnly>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptResult {
    pub results: Vec<StatementResult>,
    /// Set when a statement failed; `results` holds what ran before it.
    pub error: Option<String>,
    pub elapsed_ms: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableInfo {
    pub name: String,
    pub kind: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub primary_key: bool,
    pub default: Option<String>,
    /// MySQL EXTRA (auto_increment, on update ...), "identity" on Postgres.
    pub extra: Option<String>,
}

/// A foreign key, from `namespace.table(columns)` to `ref_namespace.ref_table(ref_columns)`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForeignKey {
    pub name: String,
    pub namespace: String,
    pub table: String,
    pub columns: Vec<String>,
    pub ref_namespace: String,
    pub ref_table: String,
    /// Empty entries on SQLite mean "the referenced table's primary key".
    pub ref_columns: Vec<String>,
    pub on_update: String,
    pub on_delete: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub primary: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphColumn {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub primary_key: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphTable {
    pub name: String,
    pub kind: String,
    pub columns: Vec<GraphColumn>,
}

/// Every table, column and foreign key of a schema, for the ER diagram.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaGraph {
    pub tables: Vec<GraphTable>,
    pub foreign_keys: Vec<ForeignKey>,
}

/// Relations and indexes of one table, for the structure editor.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableMeta {
    pub foreign_keys: Vec<ForeignKey>,
    /// Foreign keys of other tables pointing at this one.
    pub referenced_by: Vec<ForeignKey>,
    pub indexes: Vec<IndexInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderBy {
    pub column: String,
    pub desc: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableQuery {
    pub namespace: String,
    pub table: String,
    pub filter: Option<String>,
    pub order_by: Option<OrderBy>,
    pub limit: u64,
    pub offset: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TablePage {
    pub result: StatementResult,
    pub total: Option<u64>,
}

#[derive(Deserialize)]
pub struct KeyValue {
    pub column: String,
    pub value: Option<String>,
}

/// A statement saving grid edits: (label, SQL, bound values, must affect exactly one row).
pub(crate) type Change = (&'static str, String, Vec<Option<String>>, bool);

/// Sets `column = value` on the row identified by `key` (its primary key values).
#[derive(Deserialize)]
pub struct CellEdit {
    pub key: Vec<KeyValue>,
    pub column: String,
    pub value: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct TableChanges {
    pub updates: Vec<CellEdit>,
    /// Primary key values of each row to delete.
    pub deletes: Vec<Vec<KeyValue>>,
    /// Explicitly set columns of each new row; the others get their DEFAULT.
    pub inserts: Vec<Vec<KeyValue>>,
}

enum Backend {
    Sqlite {
        pool: SqlitePool,
        console: Arc<Mutex<SqliteConnection>>,
    },
    MySql {
        pool: MySqlPool,
        console: Arc<Mutex<MySqlConnection>>,
    },
    Postgres {
        pool: PgPool,
        console: Arc<Mutex<PgConnection>>,
    },
    /// A SQLite file on an SSH server, through its sqlite3 shell (see sqlite_ssh.rs).
    SqliteSsh(Arc<sqlite_ssh::Remote>),
}

/// How to interrupt the console connection from elsewhere.
enum ConsoleHandle {
    /// Raw `sqlite3*` of the console connection (`sqlite3_interrupt` is thread-safe).
    Sqlite(usize),
    MySql(u64),
    Postgres(i32),
    /// SQLite over SSH: the remote session interrupts its own process.
    Remote,
}

// Every FK query returns: name, ns, table, column, ref ns, ref table, ref column, on update, on delete.
macro_rules! pg_fk {
    ($where:literal) => {
        concat!(
            "SELECT c.conname::text, n.nspname::text, t.relname::text, a.attname::text, \
               rn.nspname::text, rc.relname::text, ra.attname::text, \
               CASE c.confupdtype WHEN 'r' THEN 'RESTRICT' WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL' \
                 WHEN 'd' THEN 'SET DEFAULT' ELSE 'NO ACTION' END, \
               CASE c.confdeltype WHEN 'r' THEN 'RESTRICT' WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL' \
                 WHEN 'd' THEN 'SET DEFAULT' ELSE 'NO ACTION' END \
             FROM pg_constraint c \
             JOIN pg_class t ON t.oid = c.conrelid JOIN pg_namespace n ON n.oid = t.relnamespace \
             JOIN pg_class rc ON rc.oid = c.confrelid JOIN pg_namespace rn ON rn.oid = rc.relnamespace \
             CROSS JOIN LATERAL unnest(c.conkey, c.confkey) WITH ORDINALITY AS k(attnum, refattnum, ord) \
             JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum \
             JOIN pg_attribute ra ON ra.attrelid = c.confrelid AND ra.attnum = k.refattnum \
             WHERE c.contype = 'f' AND ",
            $where,
            " ORDER BY 2, 3, 1, k.ord"
        )
    };
}
macro_rules! my_fk {
    ($where:literal) => {
        concat!(
            "SELECT k.CONSTRAINT_NAME, k.TABLE_SCHEMA, k.TABLE_NAME, k.COLUMN_NAME, \
               k.REFERENCED_TABLE_SCHEMA, k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME, \
               r.UPDATE_RULE, r.DELETE_RULE \
             FROM information_schema.KEY_COLUMN_USAGE k \
             JOIN information_schema.REFERENTIAL_CONSTRAINTS r ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA \
               AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND r.TABLE_NAME = k.TABLE_NAME \
             WHERE k.REFERENCED_TABLE_NAME IS NOT NULL AND ",
            $where,
            " ORDER BY k.TABLE_SCHEMA, k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION"
        )
    };
}

// Declared after the FK query macros, which it uses.
#[path = "snapshot.rs"]
pub mod snapshot;

pub struct Session {
    backend: Backend,
    console_handle: ConsoleHandle,
    pub version: String,
    current_ns: Mutex<Option<String>>,
    /// The console result left open past `MAX_ROWS`, if any.
    cursors: paging::Cursors,
    /// What the console's transaction handling remembers (see tx.rs).
    tx: tx::TxSlot,
    // Kept alive for as long as the session; dropping it closes the tunnel.
    _tunnel: Option<Tunnel>,
}

impl Session {
    pub async fn open(cfg: &ConnectionConfig, password: Option<&str>, tunnel: Option<Tunnel>) -> Result<Self> {
        crate::tls::install_default_provider();
        let (host, port) = match &tunnel {
            Some(t) => ("127.0.0.1".to_owned(), t.local_port),
            None => (
                if cfg.host.is_empty() { "127.0.0.1".to_owned() } else { cfg.host.clone() },
                if cfg.port == 0 { cfg.kind.default_port() } else { cfg.port },
            ),
        };
        let password = password.unwrap_or_default();
        let database = cfg.database.as_deref().filter(|d| !d.is_empty());
        let timeout = Duration::from_secs(15);

        let (backend, console_handle) = match cfg.kind {
            DbKind::Sqlite => {
                let path = cfg
                    .file_path
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| Error::msg("No SQLite file selected"))?;
                let opts = SqliteConnectOptions::new().filename(path).create_if_missing(true);
                let pool =
                    SqlitePoolOptions::new().max_connections(3).acquire_timeout(timeout).connect_with(opts).await?;
                let mut console = pool.acquire().await?.detach();
                let raw = console.lock_handle().await?.as_raw_handle().as_ptr() as usize;
                (Backend::Sqlite { pool, console: Arc::new(Mutex::new(console)) }, ConsoleHandle::Sqlite(raw))
            }
            DbKind::Mysql | DbKind::Mariadb => {
                let opts = mysql_options(cfg, &host, port, password, database, tunnel.is_some())?;
                let pool = MySqlPoolOptions::new()
                    .max_connections(3)
                    .acquire_timeout(timeout)
                    .connect_with(opts)
                    .await
                    .map_err(|e| tls_error(cfg, e))?;
                let mut console = pool.acquire().await?.detach();
                let id: u64 = sqlx::query_scalar("SELECT CONNECTION_ID()").fetch_one(&mut console).await?;
                // A result paused past the row cap leaves the server waiting to send the rest:
                // don't let it drop the connection after the default 60 s.
                console.execute(sqlx::raw_sql("SET SESSION net_write_timeout = 86400")).await?;
                (Backend::MySql { pool, console: Arc::new(Mutex::new(console)) }, ConsoleHandle::MySql(id))
            }
            DbKind::Postgres => {
                let opts = pg_options(cfg, &host, port, password, database, tunnel.is_some())?;
                let pool = PgPoolOptions::new()
                    .max_connections(3)
                    .acquire_timeout(timeout)
                    .connect_with(opts)
                    .await
                    .map_err(|e| tls_error(cfg, e))?;
                let mut console = pool.acquire().await?.detach();
                let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut console).await?;
                (Backend::Postgres { pool, console: Arc::new(Mutex::new(console)) }, ConsoleHandle::Postgres(pid))
            }
            // Redis sessions live in redis_db.rs; lib.rs never opens one here.
            DbKind::Redis => return Err(Error::msg("Redis connections don't open SQL sessions")),
            // MongoDB sessions live in mongo_db.rs.
            DbKind::Mongo => return Err(Error::msg("MongoDB connections don't open SQL sessions")),
            // ClickHouse sessions live in clickhouse_db.rs (its HTTP interface, not sqlx).
            DbKind::Clickhouse => return Err(Error::msg("ClickHouse connections don't open sqlx sessions")),
        };

        let mut session = Session {
            backend,
            console_handle,
            version: String::new(),
            current_ns: Mutex::new(None),
            cursors: Default::default(),
            tx: Default::default(),
            _tunnel: tunnel,
        };
        let version_sql = match cfg.kind {
            DbKind::Sqlite => "SELECT 'SQLite ' || sqlite_version()",
            DbKind::Mysql | DbKind::Mariadb => "SELECT CONCAT(@@version_comment, ' ', VERSION())",
            DbKind::Postgres | DbKind::Redis | DbKind::Mongo | DbKind::Clickhouse => "SELECT version()",
        };
        session.version =
            session.meta_strings(version_sql, &[]).await?.into_iter().flatten().flatten().next().unwrap_or_default();
        *session.current_ns.lock().await = database.map(str::to_owned).or(match cfg.kind {
            DbKind::Sqlite => Some("main".into()),
            DbKind::Postgres => Some("public".into()),
            _ => None,
        });
        Ok(session)
    }

    /// A session on a SQLite file over SSH (see sqlite_ssh.rs).
    pub fn from_remote(remote: sqlite_ssh::Remote) -> Self {
        Session {
            version: remote.version.clone(),
            backend: Backend::SqliteSsh(Arc::new(remote)),
            console_handle: ConsoleHandle::Remote,
            current_ns: Mutex::new(Some("main".into())),
            cursors: Default::default(),
            tx: Default::default(),
            _tunnel: None,
        }
    }

    /// SQLite, local or over SSH: the same SQL dialect and introspection.
    pub(crate) fn is_sqlite(&self) -> bool {
        matches!(self.backend, Backend::Sqlite { .. } | Backend::SqliteSsh(_))
    }

    /// Interrupts whatever runs on the console connection. Goes through another
    /// connection (or `sqlite3_interrupt`), since the console one is busy.
    pub async fn cancel(&self) -> Result<()> {
        // A paused result is released too (its rows stop where they are).
        self.cursors.cancel();
        match (&self.backend, &self.console_handle) {
            (Backend::Sqlite { .. }, ConsoleHandle::Sqlite(raw)) => {
                // SAFETY: the pointer belongs to the console connection, which lives as long as
                // `self`; sqlite3_interrupt may be called from any thread while it is open.
                unsafe { libsqlite3_sys::sqlite3_interrupt(*raw as *mut libsqlite3_sys::sqlite3) };
            }
            (Backend::MySql { pool, .. }, ConsoleHandle::MySql(id)) => {
                pool.execute(sqlx::raw_sql(AssertSqlSafe(format!("KILL QUERY {id}")))).await?;
            }
            (Backend::Postgres { pool, .. }, ConsoleHandle::Postgres(pid)) => {
                sqlx::query("SELECT pg_cancel_backend($1)").bind(*pid).execute(pool).await?;
            }
            (Backend::SqliteSsh(remote), _) => remote.cancel().await?,
            _ => unreachable!("console handle always matches the backend"),
        }
        Ok(())
    }

    /// Runs a (possibly multi-statement) script on the console connection.
    #[cfg(test)]
    pub async fn execute(&self, sql: String, namespace: Option<String>) -> ScriptResult {
        self.execute_with(sql, None, namespace).await
    }

    /// Runs a script; with `bound`, its statements one by one with their query parameters
    /// bound (see params.rs; `sql` is then ignored).
    pub async fn execute_with(
        &self,
        sql: String,
        bound: Option<Vec<params::BoundStatement>>,
        namespace: Option<String>,
    ) -> ScriptResult {
        // A result left open holds the console connection: finish it first.
        let waiting = self.cursors.wait();
        if let Err(e) = self.cursors.release_for_query().await {
            return ScriptResult { results: vec![], error: Some(e), elapsed_ms: 0.0 };
        }
        if let Err(e) = self.use_namespace(namespace).await {
            return ScriptResult { results: vec![], error: Some(e.to_string()), elapsed_ms: 0.0 };
        }
        let mut result = match (&self.backend, bound) {
            (Backend::Sqlite { console, .. }, Some(b)) => {
                paging::run_bound(&self.cursors, waiting, console, b, sqlite_cell, SqliteQueryResult::rows_affected)
                    .await
            }
            (Backend::MySql { console, .. }, Some(b)) => {
                paging::run_bound(&self.cursors, waiting, console, b, mysql_cell, MySqlQueryResult::rows_affected).await
            }
            (Backend::Postgres { console, .. }, Some(b)) => {
                paging::run_bound(&self.cursors, waiting, console, b, pg_cell, PgQueryResult::rows_affected).await
            }
            // The sqlite3 shell has no bind API: the values go in as literals, one statement per line.
            (Backend::SqliteSsh(remote), Some(b)) => match b.iter().try_for_each(params::BoundStatement::check) {
                Ok(()) => {
                    let script = b.iter().map(params::BoundStatement::inlined).collect::<Vec<_>>().join("\n;\n");
                    remote.run_console(&self.cursors, waiting, script).await
                }
                Err(e) => ScriptResult { results: vec![], error: Some(e), elapsed_ms: 0.0 },
            },
            (Backend::Sqlite { console, .. }, None) => {
                paging::run(&self.cursors, waiting, console, sql, sqlite_cell, SqliteQueryResult::rows_affected).await
            }
            (Backend::MySql { console, .. }, None) => {
                paging::run(&self.cursors, waiting, console, sql, mysql_cell, MySqlQueryResult::rows_affected).await
            }
            (Backend::Postgres { console, .. }, None) => {
                paging::run(&self.cursors, waiting, console, sql, pg_cell, PgQueryResult::rows_affected).await
            }
            (Backend::SqliteSsh(remote), None) => remote.run_console(&self.cursors, waiting, sql).await,
        };
        self.resolve_sources(&mut result.results).await;
        result
    }

    /// One page of a table for the data editor. Runs on the pool, so it never
    /// disturbs the console session. `filter` is a raw SQL WHERE condition typed by the user.
    pub async fn fetch_table(&self, q: TableQuery) -> Result<TablePage> {
        let target = self.qualified(&q.namespace, &q.table);
        let filter = q.filter.as_deref().map(str::trim).filter(|f| !f.is_empty());
        let where_sql = filter.map(|f| format!(" WHERE {f}")).unwrap_or_default();
        let order_sql = q
            .order_by
            .as_ref()
            .map(|o| format!(" ORDER BY {} {}", self.quote(&o.column), if o.desc { "DESC" } else { "ASC" }))
            .unwrap_or_default();
        let page_sql = format!(
            "SELECT * FROM {target}{where_sql}{order_sql} LIMIT {} OFFSET {}",
            q.limit.min(MAX_ROWS as u64),
            q.offset
        );
        let count_sql = format!("SELECT COUNT(*) FROM {target}{where_sql}");

        let (page, count) = match &self.backend {
            Backend::Sqlite { pool, .. } => (
                run_script(pool, page_sql, sqlite_cell, SqliteQueryResult::rows_affected).await,
                run_script(pool, count_sql, sqlite_cell, SqliteQueryResult::rows_affected).await,
            ),
            Backend::MySql { pool, .. } => (
                run_script(pool, page_sql, mysql_cell, MySqlQueryResult::rows_affected).await,
                run_script(pool, count_sql, mysql_cell, MySqlQueryResult::rows_affected).await,
            ),
            Backend::Postgres { pool, .. } => (
                run_script(pool, page_sql, pg_cell, PgQueryResult::rows_affected).await,
                run_script(pool, count_sql, pg_cell, PgQueryResult::rows_affected).await,
            ),
            Backend::SqliteSsh(remote) => (remote.script(&page_sql).await, remote.script(&count_sql).await),
        };
        if let Some(e) = page.error {
            return Err(Error::msg(e));
        }
        let mut result = page.results.into_iter().next().unwrap_or_default();
        if result.columns.is_empty() {
            // Empty page: still show the headers.
            result.columns = self
                .columns(&q.namespace, &q.table)
                .await?
                .into_iter()
                .map(|c| ColumnMeta { name: c.name, type_name: c.data_type })
                .collect();
        }
        let total = count
            .results
            .first()
            .and_then(|r| r.rows.first())
            .and_then(|row| row.first())
            .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
        Ok(TablePage { result, total })
    }

    /// Runs DDL statements (structure changes). Postgres and SQLite run them in one
    /// transaction; MySQL commits each DDL implicitly, so they run one by one.
    pub async fn run_ddl(&self, statements: Vec<String>) -> Result<()> {
        macro_rules! run {
            ($pool:expr, $tx:expr) => {{
                if $tx {
                    let mut tx = $pool.begin().await?;
                    for (i, sql) in statements.into_iter().enumerate() {
                        tx.execute(sqlx::raw_sql(AssertSqlSafe(sql)))
                            .await
                            .map_err(|e| Error::msg(format!("Statement {} failed: {e}. Nothing was changed.", i + 1)))?;
                    }
                    tx.commit().await?;
                } else {
                    let total = statements.len();
                    for (i, sql) in statements.into_iter().enumerate() {
                        $pool.execute(sqlx::raw_sql(AssertSqlSafe(sql))).await.map_err(|e| {
                            Error::msg(format!(
                                "Statement {} of {total} failed: {e}. The {i} statement(s) before it were already applied (MySQL can't roll back DDL).",
                                i + 1
                            ))
                        })?;
                    }
                }
            }};
        }
        match &self.backend {
            Backend::Sqlite { pool, .. } => run!(pool, true),
            Backend::MySql { pool, .. } => run!(pool, false),
            Backend::Postgres { pool, .. } => run!(pool, true),
            Backend::SqliteSsh(remote) => {
                remote.transaction(&statements, |_, _| Ok(())).await.map_err(|(i, e)| match i {
                    Some(i) => Error::msg(format!("Statement {} failed: {e}. Nothing was changed.", i + 1)),
                    None => Error::msg(format!("{e}. Nothing was changed.")),
                })?;
            }
        }
        Ok(())
    }

    /// Applies updates, deletes and inserts in one transaction: all or nothing.
    /// Updates and deletes must hit exactly one row (matched on the primary key),
    /// otherwise everything is rolled back.
    pub async fn apply_changes(&self, ns: &str, table: &str, changes: TableChanges) -> Result<u64> {
        let statements = self.change_statements(ns, table, changes).await?;
        self.apply_on_pool(statements).await
    }

    /// Saves grid edits in one transaction of their own (on the pool).
    pub(crate) async fn apply_on_pool(&self, statements: Vec<Change>) -> Result<u64> {
        if statements.is_empty() {
            return Ok(0);
        }
        macro_rules! apply {
            ($pool:expr) => {{
                let mut tx = $pool.begin().await?;
                let mut total = 0;
                for (label, sql, binds, exactly_one) in statements {
                    let mut q = sqlx::query(AssertSqlSafe(sql));
                    for b in binds {
                        q = q.bind(b);
                    }
                    // On error the transaction is dropped, which rolls it back.
                    let affected = q
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| Error::msg(format!("Row {label} failed: {e}. Nothing was saved.")))?
                        .rows_affected();
                    if exactly_one && affected != 1 {
                        tx.rollback().await?;
                        return Err(Error::msg(format!(
                            "A row {label} matched {affected} rows instead of 1 (row changed or deleted meanwhile?). Nothing was saved."
                        )));
                    }
                    total += affected;
                }
                tx.commit().await?;
                total
            }};
        }
        Ok(match &self.backend {
            Backend::Sqlite { pool, .. } => apply!(pool),
            Backend::MySql { pool, .. } => apply!(pool),
            Backend::Postgres { pool, .. } => apply!(pool),
            Backend::SqliteSsh(remote) => {
                // No bind parameters in the shell: values go in as quoted literals (sqlite_cli::literal).
                let mut sqls = Vec::with_capacity(statements.len());
                for (_, sql, binds, _) in &statements {
                    sqls.push(sqlite_cli::inline_binds(sql, binds).map_err(Error::msg)?);
                }
                let checks: Vec<(&str, bool)> = statements.iter().map(|(l, _, _, one)| (*l, *one)).collect();
                remote
                    .transaction(&sqls, |i, affected| {
                        let (label, exactly_one) = checks[i];
                        if exactly_one && affected != 1 {
                            Err(format!(
                                "A row {label} matched {affected} rows instead of 1 (row changed or deleted meanwhile?). Nothing was saved."
                            ))
                        } else {
                            Ok(())
                        }
                    })
                    .await
                    .map_err(|(i, e)| match i {
                        Some(i) if !e.ends_with("Nothing was saved.") => {
                            Error::msg(format!("Row {} failed: {e}. Nothing was saved.", checks[i].0))
                        }
                        _ if e.ends_with("Nothing was saved.") => Error::msg(e),
                        _ => Error::msg(format!("{e}. Nothing was saved.")),
                    })?
            }
        })
    }

    /// The statements that save `changes`: (label, SQL, bound values, must affect exactly one row).
    pub(crate) async fn change_statements(&self, ns: &str, table: &str, changes: TableChanges) -> Result<Vec<Change>> {
        let TableChanges { updates, deletes, inserts } = changes;
        if updates.is_empty() && deletes.is_empty() && inserts.is_empty() {
            return Ok(vec![]);
        }
        let target = self.qualified(ns, table);
        let is_pg = matches!(self.backend, Backend::Postgres { .. });
        let is_mysql = matches!(self.backend, Backend::MySql { .. });
        // Postgres is strictly typed: bind everything as text and cast to the column type.
        let types: std::collections::HashMap<String, String> = if is_pg {
            self.columns(ns, table).await?.into_iter().map(|c| (c.name, c.data_type)).collect()
        } else {
            Default::default()
        };
        let placeholder = |col: &str, n: &mut usize| {
            *n += 1;
            if is_pg {
                let ty = types.get(col).map(String::as_str).unwrap_or("text");
                format!("${n}::{ty}")
            } else {
                "?".to_owned()
            }
        };
        let where_key = |key: &[KeyValue], n: &mut usize| -> Result<String> {
            if key.is_empty() {
                return Err(Error::msg("Cannot target a row without a primary key"));
            }
            Ok(key
                .iter()
                .map(|k| format!("{} = {}", self.quote(&k.column), placeholder(&k.column, n)))
                .collect::<Vec<_>>()
                .join(" AND "))
        };

        let mut statements: Vec<Change> = Vec::new();
        for e in &updates {
            let mut n = 0;
            let set = format!("{} = {}", self.quote(&e.column), placeholder(&e.column, &mut n));
            let sql = format!("UPDATE {target} SET {set} WHERE {}", where_key(&e.key, &mut n)?);
            let mut binds = vec![e.value.clone()];
            binds.extend(e.key.iter().map(|k| k.value.clone()));
            statements.push(("update", sql, binds, true));
        }
        for key in &deletes {
            let mut n = 0;
            let sql = format!("DELETE FROM {target} WHERE {}", where_key(key, &mut n)?);
            statements.push(("delete", sql, key.iter().map(|k| k.value.clone()).collect(), true));
        }
        for row in &inserts {
            // Columns left out get their DEFAULT (auto-increment ids, timestamps...).
            let sql = if row.is_empty() {
                if is_mysql {
                    format!("INSERT INTO {target} () VALUES ()")
                } else {
                    format!("INSERT INTO {target} DEFAULT VALUES")
                }
            } else {
                let mut n = 0;
                let cols: Vec<String> = row.iter().map(|v| self.quote(&v.column)).collect();
                let vals: Vec<String> = row.iter().map(|v| placeholder(&v.column, &mut n)).collect();
                format!("INSERT INTO {target} ({}) VALUES ({})", cols.join(", "), vals.join(", "))
            };
            statements.push(("insert", sql, row.iter().map(|v| v.value.clone()).collect(), false));
        }
        Ok(statements)
    }

    fn quote(&self, ident: &str) -> String {
        match self.backend {
            Backend::MySql { .. } => quote_mysql(ident),
            _ => quote_ansi(ident),
        }
    }

    fn qualified(&self, ns: &str, table: &str) -> String {
        if ns.is_empty() { self.quote(table) } else { format!("{}.{}", self.quote(ns), self.quote(table)) }
    }

    /// Makes `namespace` the console's current schema / database, if it isn't already.
    async fn use_namespace(&self, namespace: Option<String>) -> Result<()> {
        if let Some(ns) = namespace.filter(|n| !n.is_empty()) {
            let mut current = self.current_ns.lock().await;
            if current.as_deref() != Some(ns.as_str()) {
                self.switch_namespace(&ns).await?;
                *current = Some(ns);
            }
        }
        Ok(())
    }

    async fn switch_namespace(&self, ns: &str) -> Result<()> {
        match &self.backend {
            Backend::Sqlite { .. } | Backend::SqliteSsh(_) => {}
            Backend::MySql { console, .. } => {
                let sql = format!("USE {}", quote_mysql(ns));
                console.lock().await.execute(sqlx::raw_sql(AssertSqlSafe(sql))).await?;
            }
            Backend::Postgres { console, .. } => {
                let sql = format!("SET search_path TO {}, public", quote_ansi(ns));
                console.lock().await.execute(sqlx::raw_sql(AssertSqlSafe(sql))).await?;
            }
        }
        Ok(())
    }

    pub async fn namespaces(&self) -> Result<Vec<String>> {
        let sql = match &self.backend {
            Backend::Sqlite { .. } | Backend::SqliteSsh(_) => "SELECT name FROM pragma_database_list ORDER BY seq",
            Backend::MySql { .. } => "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME",
            Backend::Postgres { .. } => {
                "SELECT nspname::text FROM pg_namespace \
                 WHERE nspname NOT LIKE 'pg\\_%' AND nspname <> 'information_schema' ORDER BY nspname"
            }
        };
        Ok(self.meta_strings(sql, &[]).await?.into_iter().flatten().flatten().collect())
    }

    pub async fn tables(&self, ns: &str) -> Result<Vec<TableInfo>> {
        let rows = match &self.backend {
            Backend::Sqlite { pool, .. } => {
                // Schema names can't be bound, so quote them as identifiers.
                let sql = format!(
                    "SELECT name, type FROM {}.sqlite_master WHERE type IN ('table','view') \
                     AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
                    quote_ansi(ns)
                );
                let rows = sqlx::query(AssertSqlSafe(sql)).fetch_all(pool).await?;
                rows.iter().map(|r| (0..2).map(|i| text(sqlite_cell(r, i))).collect()).collect::<Vec<Vec<_>>>()
            }
            Backend::SqliteSsh(_) => {
                self.meta_dynamic(format!(
                    "SELECT name, type FROM {}.sqlite_master WHERE type IN ('table','view') \
                     AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
                    quote_ansi(ns)
                ))
                .await?
            }
            _ => {
                let sql = match &self.backend {
                    Backend::MySql { .. } => {
                        "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME"
                    }
                    _ => {
                        "SELECT table_name::text, table_type::text FROM information_schema.tables \
                         WHERE table_schema = $1 ORDER BY table_name"
                    }
                };
                self.meta_strings(sql, &[ns]).await?
            }
        };
        Ok(rows
            .into_iter()
            .map(|r| {
                let kind = r.get(1).cloned().flatten().unwrap_or_default().to_lowercase();
                TableInfo {
                    name: r.first().cloned().flatten().unwrap_or_default(),
                    kind: if kind.contains("view") { "view".into() } else { "table".into() },
                }
            })
            .collect())
    }

    pub async fn columns(&self, ns: &str, table: &str) -> Result<Vec<ColumnInfo>> {
        let (sql, binds): (&'static str, [&str; 2]) = match &self.backend {
            Backend::Sqlite { .. } | Backend::SqliteSsh(_) => (
                "SELECT name, type, CASE WHEN \"notnull\" = 1 THEN 'NO' ELSE 'YES' END, \
                 CASE WHEN pk > 0 THEN 'PRI' ELSE '' END, dflt_value, NULL FROM pragma_table_info(?, ?)",
                [table, ns],
            ),
            Backend::MySql { .. } => (
                "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_KEY, COLUMN_DEFAULT, EXTRA \
                 FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION",
                [ns, table],
            ),
            Backend::Postgres { .. } => (
                "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), \
                   CASE WHEN a.attnotnull THEN 'NO' ELSE 'YES' END, \
                   CASE WHEN EXISTS (SELECT 1 FROM pg_index i WHERE i.indrelid = c.oid AND i.indisprimary \
                     AND a.attnum = ANY(i.indkey)) THEN 'PRI' ELSE '' END, \
                   pg_get_expr(d.adbin, d.adrelid), \
                   CASE WHEN a.attidentity <> '' THEN 'identity' ELSE NULL END \
                 FROM pg_attribute a \
                 JOIN pg_class c ON c.oid = a.attrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                 WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped \
                 ORDER BY a.attnum",
                [ns, table],
            ),
        };
        let rows = self.meta_strings(sql, &binds).await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let get = |i: usize| r.get(i).cloned().flatten();
                ColumnInfo {
                    name: get(0).unwrap_or_default(),
                    data_type: get(1).unwrap_or_default(),
                    nullable: get(2).as_deref() != Some("NO"),
                    primary_key: get(3).as_deref() == Some("PRI"),
                    default: get(4),
                    extra: get(5).filter(|e| !e.is_empty()),
                }
            })
            .collect())
    }

    /// The whole schema in a few queries (not one per table), for the ER diagram.
    pub async fn schema_graph(&self, ns: &str) -> Result<SchemaGraph> {
        // Column rows: table, column, type, nullable (YES/NO), key (PRI/'').
        let (col_rows, fk_rows) = match &self.backend {
            Backend::Sqlite { .. } | Backend::SqliteSsh(_) => {
                let lit = format!("'{}'", ns.replace('\'', "''"));
                let cols = self
                    .meta_dynamic(format!(
                        "SELECT m.name, p.name, p.type, CASE WHEN p.\"notnull\" = 1 THEN 'NO' ELSE 'YES' END, \
                           CASE WHEN p.pk > 0 THEN 'PRI' ELSE '' END \
                         FROM {q}.sqlite_master m JOIN pragma_table_info(m.name, {lit}) p \
                         WHERE m.type IN ('table', 'view') AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\' \
                         ORDER BY m.name, p.cid",
                        q = quote_ansi(ns)
                    ))
                    .await?;
                let fks = self
                    .meta_dynamic(format!(
                        "SELECT 'fk_' || f.id, {lit}, m.name, f.\"from\", {lit}, f.\"table\", COALESCE(f.\"to\", ''), \
                           f.on_update, f.on_delete \
                         FROM {q}.sqlite_master m JOIN pragma_foreign_key_list(m.name, {lit}) f \
                         WHERE m.type = 'table' ORDER BY m.name, f.id, f.seq",
                        q = quote_ansi(ns)
                    ))
                    .await?;
                (cols, fks)
            }
            Backend::MySql { .. } => (
                self.meta_strings(
                    "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_KEY FROM information_schema.COLUMNS \
                     WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME, ORDINAL_POSITION",
                    &[ns],
                )
                .await?,
                self.meta_strings(my_fk!("k.TABLE_SCHEMA = ?"), &[ns]).await?,
            ),
            Backend::Postgres { .. } => (
                self.meta_strings(
                    "SELECT c.relname::text, a.attname::text, format_type(a.atttypid, a.atttypmod), \
                       CASE WHEN a.attnotnull THEN 'NO' ELSE 'YES' END, \
                       CASE WHEN EXISTS (SELECT 1 FROM pg_index i WHERE i.indrelid = c.oid AND i.indisprimary \
                         AND a.attnum = ANY(i.indkey)) THEN 'PRI' ELSE '' END \
                     FROM pg_attribute a \
                     JOIN pg_class c ON c.oid = a.attrelid \
                     JOIN pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = $1 AND c.relkind IN ('r', 'v', 'm', 'p') AND a.attnum > 0 AND NOT a.attisdropped \
                     ORDER BY c.relname, a.attnum",
                    &[ns],
                )
                .await?,
                self.meta_strings(pg_fk!("n.nspname = $1"), &[ns]).await?,
            ),
        };

        let kinds: std::collections::HashMap<String, String> =
            self.tables(ns).await?.into_iter().map(|t| (t.name, t.kind)).collect();
        let mut tables: Vec<GraphTable> = Vec::new();
        for r in col_rows {
            let get = |i: usize| r.get(i).cloned().flatten().unwrap_or_default();
            let (table, column) = (
                get(0),
                GraphColumn { name: get(1), data_type: get(2), nullable: get(3) != "NO", primary_key: get(4) == "PRI" },
            );
            match tables.last_mut() {
                Some(t) if t.name == table => t.columns.push(column),
                _ => tables.push(GraphTable {
                    kind: kinds.get(&table).cloned().unwrap_or_else(|| "table".into()),
                    name: table,
                    columns: vec![column],
                }),
            }
        }
        Ok(SchemaGraph { tables, foreign_keys: group_foreign_keys(fk_rows) })
    }

    pub async fn table_meta(&self, ns: &str, table: &str) -> Result<TableMeta> {
        let (out_rows, in_rows, idx_rows) = match &self.backend {
            Backend::Sqlite { .. } | Backend::SqliteSsh(_) => {
                let outgoing = self
                    .meta_strings(
                        "SELECT 'fk_' || f.id, ?, ?, f.\"from\", ?, f.\"table\", COALESCE(f.\"to\", ''), f.on_update, f.on_delete \
                         FROM pragma_foreign_key_list(?, ?) f ORDER BY f.id, f.seq",
                        &[ns, table, ns, table, ns],
                    )
                    .await?;
                // Incoming relations are found by scanning every table of the main schema.
                let incoming = if ns == "main" {
                    self.meta_strings(
                        "SELECT 'fk_' || f.id, 'main', m.name, f.\"from\", 'main', f.\"table\", COALESCE(f.\"to\", ''), \
                           f.on_update, f.on_delete \
                         FROM sqlite_master m JOIN pragma_foreign_key_list(m.name) f \
                         WHERE m.type = 'table' AND f.\"table\" = ? COLLATE NOCASE ORDER BY m.name, f.id, f.seq",
                        &[table],
                    )
                    .await?
                } else {
                    vec![]
                };
                let indexes = self
                    .meta_strings(
                        "SELECT il.name, COALESCE(ii.name, '(expression)'), CASE WHEN il.\"unique\" THEN 'YES' ELSE 'NO' END, \
                           CASE WHEN il.origin = 'pk' THEN 'YES' ELSE 'NO' END \
                         FROM pragma_index_list(?, ?) il JOIN pragma_index_info(il.name, ?) ii ORDER BY il.name, ii.seqno",
                        &[table, ns, ns],
                    )
                    .await?;
                (outgoing, incoming, indexes)
            }
            Backend::MySql { .. } => (
                self.meta_strings(my_fk!("k.TABLE_SCHEMA = ? AND k.TABLE_NAME = ?"), &[ns, table]).await?,
                self.meta_strings(my_fk!("k.REFERENCED_TABLE_SCHEMA = ? AND k.REFERENCED_TABLE_NAME = ?"), &[ns, table])
                    .await?,
                self.meta_strings(
                    "SELECT INDEX_NAME, COALESCE(COLUMN_NAME, '(expression)'), CASE WHEN NON_UNIQUE = 0 THEN 'YES' ELSE 'NO' END, \
                       CASE WHEN INDEX_NAME = 'PRIMARY' THEN 'YES' ELSE 'NO' END \
                     FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
                     ORDER BY INDEX_NAME, SEQ_IN_INDEX",
                    &[ns, table],
                )
                .await?,
            ),
            Backend::Postgres { .. } => (
                self.meta_strings(pg_fk!("n.nspname = $1 AND t.relname = $2"), &[ns, table]).await?,
                self.meta_strings(pg_fk!("rn.nspname = $1 AND rc.relname = $2"), &[ns, table]).await?,
                self.meta_strings(
                    "SELECT i.relname::text, COALESCE(a.attname::text, '(expression)'), \
                       CASE WHEN ix.indisunique THEN 'YES' ELSE 'NO' END, CASE WHEN ix.indisprimary THEN 'YES' ELSE 'NO' END \
                     FROM pg_index ix \
                     JOIN pg_class t ON t.oid = ix.indrelid JOIN pg_namespace n ON n.oid = t.relnamespace \
                     JOIN pg_class i ON i.oid = ix.indexrelid \
                     CROSS JOIN LATERAL unnest(ix.indkey::int2[]) WITH ORDINALITY AS k(attnum, ord) \
                     LEFT JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = k.attnum AND k.attnum > 0 \
                     WHERE n.nspname = $1 AND t.relname = $2 ORDER BY 1, k.ord",
                    &[ns, table],
                )
                .await?,
            ),
        };

        Ok(TableMeta {
            foreign_keys: group_foreign_keys(out_rows),
            referenced_by: group_foreign_keys(in_rows),
            indexes: group_indexes(idx_rows),
        })
    }

    /// Runs an introspection query on the pool, every cell rendered as text.
    async fn meta_strings(&self, sql: &'static str, binds: &[&str]) -> Result<Vec<Vec<Option<String>>>> {
        macro_rules! run {
            ($pool:expr, $cell:expr) => {{
                let mut q = sqlx::query(sql);
                for b in binds {
                    q = q.bind(b.to_string());
                }
                let rows = q.fetch_all($pool).await?;
                rows.iter().map(|r| (0..r.len()).map(|i| text($cell(r, i))).collect()).collect()
            }};
        }
        Ok(match &self.backend {
            Backend::Sqlite { pool, .. } => run!(pool, sqlite_cell),
            Backend::MySql { pool, .. } => run!(pool, mysql_cell),
            Backend::Postgres { pool, .. } => run!(pool, pg_cell),
            Backend::SqliteSsh(remote) => remote.query_text(sql, binds).await?,
        })
    }

    /// The next rows of a console result left open past `MAX_ROWS`.
    pub async fn fetch_rows(&self, cursor: u64, max: usize) -> Result<paging::ResultPage> {
        let mut page = self.cursors.fetch(cursor, max).await?;
        self.resolve_sources(&mut page.rest).await;
        Ok(page)
    }

    /// Lets go of a console result left open (its console was closed).
    pub fn release_rows(&self, cursor: u64) {
        self.cursors.release(Some(cursor));
    }

    pub async fn close(&self) {
        self.cursors.release(None);
        match &self.backend {
            Backend::Sqlite { pool, .. } => pool.close().await,
            Backend::MySql { pool, .. } => pool.close().await,
            Backend::Postgres { pool, .. } => pool.close().await,
            Backend::SqliteSsh(remote) => remote.close().await,
        }
    }
}

/// Multi-column keys come back one row per column: fold consecutive rows of the same constraint.
fn group_foreign_keys(rows: Vec<Vec<Option<String>>>) -> Vec<ForeignKey> {
    let mut out: Vec<ForeignKey> = Vec::new();
    for r in rows {
        let get = |i: usize| r.get(i).cloned().flatten().unwrap_or_default();
        let (name, namespace, table) = (get(0), get(1), get(2));
        match out.last_mut() {
            Some(fk) if fk.name == name && fk.namespace == namespace && fk.table == table => {
                fk.columns.push(get(3));
                fk.ref_columns.push(get(6));
            }
            _ => out.push(ForeignKey {
                name,
                namespace,
                table,
                columns: vec![get(3)],
                ref_namespace: get(4),
                ref_table: get(5),
                ref_columns: vec![get(6)],
                on_update: get(7).to_uppercase(),
                on_delete: get(8).to_uppercase(),
            }),
        }
    }
    out
}

fn group_indexes(rows: Vec<Vec<Option<String>>>) -> Vec<IndexInfo> {
    let mut out: Vec<IndexInfo> = Vec::new();
    for r in rows {
        let get = |i: usize| r.get(i).cloned().flatten().unwrap_or_default();
        let name = get(0);
        match out.last_mut() {
            Some(ix) if ix.name == name => ix.columns.push(get(1)),
            _ => out.push(IndexInfo { columns: vec![get(1)], unique: get(2) == "YES", primary: get(3) == "YES", name }),
        }
    }
    out
}

async fn run_script<'e, DB, E>(
    exec: E,
    sql: String,
    cell: fn(&DB::Row, usize) -> Value,
    affected: fn(&DB::QueryResult) -> u64,
) -> ScriptResult
where
    DB: Database,
    E: Executor<'e, Database = DB> + 'e,
{
    let start = Instant::now();
    let mut lap = Instant::now();
    let mut results = Vec::new();
    let mut current = StatementResult::default();
    let mut error = None;

    let mut stream = sqlx::raw_sql(AssertSqlSafe(sql)).fetch_many(exec);
    loop {
        match stream.try_next().await {
            Ok(Some(Either::Right(row))) => {
                if current.columns.is_empty() {
                    current.columns = row
                        .columns()
                        .iter()
                        .map(|c| ColumnMeta { name: c.name().to_owned(), type_name: c.type_info().name().to_owned() })
                        .collect();
                }
                if current.rows.len() < MAX_ROWS {
                    current.rows.push((0..row.len()).map(|i| cell(&row, i)).collect());
                } else {
                    current.truncated = true;
                }
            }
            Ok(Some(Either::Left(done))) => {
                current.rows_affected = affected(&done);
                current.elapsed_ms = lap.elapsed().as_secs_f64() * 1000.0;
                results.push(std::mem::take(&mut current));
                lap = Instant::now();
            }
            Ok(None) => break,
            Err(e) => {
                error = Some(e.to_string());
                break;
            }
        }
    }
    if !current.columns.is_empty() {
        current.elapsed_ms = lap.elapsed().as_secs_f64() * 1000.0;
        results.push(current);
    }
    ScriptResult { results, error, elapsed_ms: start.elapsed().as_secs_f64() * 1000.0 }
}

// ---- TLS -------------------------------------------------------------------

/// Through an SSH tunnel the server is reached as 127.0.0.1, so its certificate can't
/// match the host name: full verification would always fail there.
fn tls_mode(cfg: &ConnectionConfig, tunneled: bool) -> Result<SslMode> {
    if tunneled && cfg.ssl_mode == SslMode::VerifyFull {
        return Err(Error::msg(
            "\"Verify full\" can't check the host name through an SSH tunnel (the server is reached as 127.0.0.1). \
             Use \"Verify CA\": the tunnel already encrypts the traffic up to the SSH server.",
        ));
    }
    Ok(cfg.ssl_mode)
}

pub(crate) fn ssl_ca(cfg: &ConnectionConfig) -> Option<&str> {
    cfg.ssl_ca.as_deref().map(str::trim).filter(|p| !p.is_empty())
}

fn mysql_options(
    cfg: &ConnectionConfig,
    host: &str,
    port: u16,
    password: &str,
    database: Option<&str>,
    tunneled: bool,
) -> Result<MySqlConnectOptions> {
    let mut opts = MySqlConnectOptions::new().host(host).port(port).username(&cfg.user).password(password).ssl_mode(
        match tls_mode(cfg, tunneled)? {
            SslMode::Disable => MySqlSslMode::Disabled,
            SslMode::Prefer => MySqlSslMode::Preferred,
            SslMode::Require => MySqlSslMode::Required,
            SslMode::VerifyCa => MySqlSslMode::VerifyCa,
            SslMode::VerifyFull => MySqlSslMode::VerifyIdentity,
        },
    );
    if let Some(ca) = ssl_ca(cfg) {
        opts = opts.ssl_ca(ca);
    }
    if let Some(id) = client_identity(cfg)? {
        opts = opts.ssl_client_cert_from_pem(id.cert).ssl_client_key_from_pem(id.key);
    }
    if let Some(db) = database {
        opts = opts.database(db);
    }
    Ok(opts)
}

fn pg_options(
    cfg: &ConnectionConfig,
    host: &str,
    port: u16,
    password: &str,
    database: Option<&str>,
    tunneled: bool,
) -> Result<PgConnectOptions> {
    let mut opts = PgConnectOptions::new()
        .host(host)
        .port(port)
        .username(&cfg.user)
        .password(password)
        .database(database.unwrap_or("postgres"))
        .application_name("RustGrip")
        .ssl_mode(match tls_mode(cfg, tunneled)? {
            SslMode::Disable => PgSslMode::Disable,
            SslMode::Prefer => PgSslMode::Prefer,
            SslMode::Require => PgSslMode::Require,
            SslMode::VerifyCa => PgSslMode::VerifyCa,
            SslMode::VerifyFull => PgSslMode::VerifyFull,
        });
    if let Some(ca) = ssl_ca(cfg) {
        opts = opts.ssl_root_cert(ca);
    }
    if let Some(id) = client_identity(cfg)? {
        opts = opts.ssl_client_cert_from_pem(id.cert).ssl_client_key_from_pem(id.key);
    }
    Ok(opts)
}

/// Client certificate and key for mutual TLS, as PEM.
pub(crate) struct ClientIdentity {
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
}

fn path_of(p: &Option<String>) -> Option<&str> {
    p.as_deref().map(str::trim).filter(|p| !p.is_empty())
}

/// The client certificate and key, read here rather than by sqlx so a missing file or an
/// encrypted key gets a clear message. `None` without TLS: there is nothing to send them over.
pub(crate) fn client_identity(cfg: &ConnectionConfig) -> Result<Option<ClientIdentity>> {
    if cfg.kind == DbKind::Sqlite || cfg.ssl_mode == SslMode::Disable {
        return Ok(None);
    }
    let (cert, key) = match (path_of(&cfg.ssl_cert), path_of(&cfg.ssl_key)) {
        (None, None) => return Ok(None),
        (Some(_), None) => {
            return Err(Error::msg("A client certificate needs its private key: choose the client key too"));
        }
        (None, Some(_)) => {
            return Err(Error::msg("A client key needs its certificate: choose the client certificate too"));
        }
        (Some(cert), Some(key)) => (cert, key),
    };
    let read = |what: &str, path: &str| {
        std::fs::read(path).map_err(|e| Error::msg(format!("Can't read the client {what} {path}: {e}")))
    };
    let identity = ClientIdentity { cert: read("certificate", cert)?, key: read("key", key)? };
    check_identity(&identity, cert, key)?;
    Ok(Some(identity))
}

/// What rustls can't use, caught before connecting. rustls (through sqlx) reads only
/// unencrypted keys: PKCS#8, PKCS#1 (RSA) or SEC1 (EC).
fn check_identity(id: &ClientIdentity, cert_path: &str, key_path: &str) -> Result<()> {
    let cert = String::from_utf8_lossy(&id.cert);
    let key = String::from_utf8_lossy(&id.key);
    if !cert.contains("-----BEGIN CERTIFICATE-----") {
        return Err(Error::msg(format!("{cert_path} isn't a PEM certificate (-----BEGIN CERTIFICATE-----)")));
    }
    if key.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----") || key.contains("Proc-Type: 4,ENCRYPTED") {
        return Err(Error::msg(format!(
            "The client key {key_path} is protected by a passphrase, which RustGrip can't use. \
             Save a copy without it (openssl pkey -in key.pem -out key-plain.pem) and keep that file private."
        )));
    }
    if !["-----BEGIN PRIVATE KEY-----", "-----BEGIN RSA PRIVATE KEY-----", "-----BEGIN EC PRIVATE KEY-----"]
        .iter()
        .any(|h| key.contains(h))
    {
        return Err(Error::msg(format!("{key_path} isn't a PEM private key (PKCS#8, RSA or EC)")));
    }
    Ok(())
}

/// Puts the TLS failures a client certificate can cause into words; other errors pass through.
fn tls_error(cfg: &ConnectionConfig, e: sqlx::Error) -> Error {
    if path_of(&cfg.ssl_cert).is_none() {
        return e.into();
    }
    client_certificate_error(&e.to_string()).unwrap_or_else(|| e.into())
}

/// The client certificate problem a TLS error describes, if it's one (shared with Redis).
pub(crate) fn client_certificate_error(detail: &str) -> Option<Error> {
    if detail.contains("KeyMismatch") {
        return Some(Error::msg("The client key doesn't match the client certificate"));
    }
    if detail.contains("failed to parse private key") {
        return Some(Error::msg("The client key's type isn't supported (use RSA, ECDSA or Ed25519)"));
    }
    if let Some(alert) = detail.split("received fatal alert: ").nth(1) {
        let alert = alert.split_whitespace().next().unwrap_or_default();
        const REJECTED: [&str; 9] = [
            "BadCertificate",
            "UnsupportedCertificate",
            "CertificateRevoked",
            "CertificateExpired",
            "CertificateUnknown",
            "UnknownCA",
            "AccessDenied",
            "CertificateRequired",
            "DecryptError",
        ];
        if REJECTED.contains(&alert) {
            return Some(Error::msg(format!("The server rejected the client certificate ({alert})")));
        }
    }
    None
}

// ---- value conversion ------------------------------------------------------

fn text(v: Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s),
        other => Some(other.to_string()),
    }
}

/// Integers beyond JS's safe range go out as strings so they don't get rounded.
fn int(v: i128) -> Value {
    const SAFE: i128 = (1 << 53) - 1;
    if (-SAFE..=SAFE).contains(&v) { Value::from(v as i64) } else { Value::String(v.to_string()) }
}

fn float(v: f64) -> Value {
    serde_json::Number::from_f64(v).map(Value::Number).unwrap_or_else(|| Value::String(v.to_string()))
}

fn blob(b: Vec<u8>) -> Value {
    if let Ok(s) = std::str::from_utf8(&b)
        && !s.chars().any(|c| c.is_control() && !c.is_whitespace())
    {
        return Value::String(s.to_owned());
    }
    let hex: String = b.iter().take(32).map(|x| format!("{x:02X}")).collect();
    let more = if b.len() > 32 { "…" } else { "" };
    Value::String(format!("0x{hex}{more} ({} bytes)", b.len()))
}

/// Tries each type in order; the first one sqlx accepts for that column wins.
/// Falls back to reading the raw bytes as text (simple/text protocols).
macro_rules! cascade {
    ($row:expr, $i:expr; $($t:ty => $conv:expr),+ $(,)?) => {{
        let row = $row;
        let i = $i;
        $(
            if let Ok(v) = row.try_get::<Option<$t>, _>(i) {
                return v.map($conv).unwrap_or(Value::Null);
            }
        )+
        // Raw bytes read as text: only if they are text (a binary value, e.g. an array of a type
        // listed nowhere, is valid UTF-8 full of NULs).
        if let Ok(v) = row.try_get_unchecked::<Option<String>, _>(i)
            && v.as_deref().is_none_or(|s| !s.chars().any(|c| c.is_control() && !c.is_whitespace()))
        {
            return v.map(Value::String).unwrap_or(Value::Null);
        }
        if let Ok(v) = row.try_get_unchecked::<Option<Vec<u8>>, _>(i) {
            return v.map(blob).unwrap_or(Value::Null);
        }
        Value::String("<unsupported>".into())
    }};
}

fn sqlite_cell(row: &SqliteRow, i: usize) -> Value {
    cascade!(row, i;
        i64 => |v| int(v as i128),
        f64 => float,
        String => Value::String,
        Vec<u8> => blob,
    )
}

fn mysql_cell(row: &MySqlRow, i: usize) -> Value {
    match row.columns().get(i).map(|c| c.type_info().name()) {
        Some(kind @ ("TIME" | "DATE" | "DATETIME" | "TIMESTAMP")) => {
            if let Some(v) = mysql_temporal(row, i, kind) {
                return v;
            }
        }
        // A FLOAT is 4 bytes in the binary protocol: its shortest text, as the text protocol
        // sends it (1.1, not 1.100000023841858).
        Some("FLOAT") => {
            if let Ok(v) = row.try_get::<Option<f32>, _>(i) {
                return v.map(|f| f.to_string().parse().map_or(Value::Null, float)).unwrap_or(Value::Null);
            }
        }
        _ => {}
    }
    cascade!(row, i;
        i64 => |v| int(v as i128),
        u64 => |v| int(v as i128),
        f64 => float,
        Decimal => |d| Value::String(d.to_string()),
        String => Value::String,
        NaiveDateTime => |d| Value::String(d.to_string()),
        DateTime<Utc> => |d| Value::String(d.naive_utc().to_string()),
        NaiveDate => |d| Value::String(d.to_string()),
        NaiveTime => |d| Value::String(d.to_string()),
        serde_json::Value => |j| Value::String(j.to_string()),
        Vec<u8> => blob,
    )
}

/// A TIME, DATE, DATETIME or TIMESTAMP value written the same way from the text protocol (a
/// statement without parameters) and the binary one (with parameters), including what chrono
/// can't hold: TIME past 24 h or negative (`-838:59:59`), zero dates (`0000-00-00`). Fractions
/// as chrono writes them (`.250`, `.000125`). None: unreadable.
fn mysql_temporal(row: &MySqlRow, i: usize, kind: &str) -> Option<Value> {
    // The bytes as they came: sqlx reads a zero date of the binary protocol as NULL.
    let raw = row.try_get_raw(i).ok()?;
    let Ok(b) = <&[u8] as sqlx::Decode<sqlx::MySql>>::decode(raw) else { return Some(Value::Null) };
    let t = MyTemporal::read(b, kind == "TIME")?;
    Some(Value::String(t.to_text(kind)))
}

/// The fields of a MySQL temporal value. `days` is only set by the binary protocol's TIME.
#[derive(Default, Debug, PartialEq)]
struct MyTemporal {
    negative: bool,
    year: u32,
    month: u32,
    day: u32,
    hours: u32,
    minutes: u32,
    seconds: u32,
    micros: u32,
}

impl MyTemporal {
    fn read(b: &[u8], time: bool) -> Option<Self> {
        // Binary: a length byte (0, 4, 7, 8, 11 or 12), then the fields. Text starts with a digit
        // or `-`.
        match b.first() {
            Some(&len) if usize::from(len) + 1 == b.len() && len < 13 => Self::from_binary(&b[1..], time),
            _ => Self::from_text(std::str::from_utf8(b).ok()?, time),
        }
    }

    fn from_binary(f: &[u8], time: bool) -> Option<Self> {
        let le32 = |s: &[u8]| s.try_into().ok().map(u32::from_le_bytes);
        let mut t = Self::default();
        if time {
            if f.is_empty() {
                return Some(t);
            }
            if f.len() < 8 {
                return None;
            }
            t.negative = f[0] == 1;
            t.hours = le32(&f[1..5])?.checked_mul(24)?.checked_add(f[5].into())?;
            (t.minutes, t.seconds) = (f[6].into(), f[7].into());
            if f.len() >= 12 {
                t.micros = le32(&f[8..12])?;
            }
            return Some(t);
        }
        if !f.is_empty() {
            t.year = u16::from_le_bytes(f.get(0..2)?.try_into().ok()?).into();
            (t.month, t.day) = (u32::from(*f.get(2)?), u32::from(*f.get(3)?));
        }
        if f.len() >= 7 {
            (t.hours, t.minutes, t.seconds) = (f[4].into(), f[5].into(), f[6].into());
        }
        if f.len() >= 11 {
            t.micros = le32(&f[7..11])?;
        }
        Some(t)
    }

    fn from_text(s: &str, time: bool) -> Option<Self> {
        let num = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<u32>().ok()).flatten();
        let mut t = Self::default();
        let (rest, frac) = s.split_once('.').map_or((s, None), |(a, b)| (a, Some(b)));
        if let Some(frac) = frac {
            if frac.is_empty() || frac.len() > 6 {
                return None;
            }
            t.micros = num(frac)? * 10u32.pow(6 - frac.len() as u32);
        }
        let clock = |t: &mut Self, c: &str| -> Option<()> {
            let mut it = c.split(':');
            (t.hours, t.minutes, t.seconds) = (num(it.next()?)?, num(it.next()?)?, num(it.next()?)?);
            it.next().is_none().then_some(())
        };
        if time {
            let rest = match rest.strip_prefix('-') {
                Some(r) => {
                    t.negative = true;
                    r
                }
                None => rest,
            };
            clock(&mut t, rest)?;
            return Some(t);
        }
        let (date, clock_part) = rest.split_once(' ').map_or((rest, None), |(a, b)| (a, Some(b)));
        let mut it = date.split('-');
        (t.year, t.month, t.day) = (num(it.next()?)?, num(it.next()?)?, num(it.next()?)?);
        if it.next().is_some() {
            return None;
        }
        if let Some(c) = clock_part {
            clock(&mut t, c)?;
        }
        Some(t)
    }

    fn to_text(&self, kind: &str) -> String {
        let frac = match self.micros {
            0 => String::new(),
            m if m % 1000 == 0 => format!(".{:03}", m / 1000),
            m => format!(".{m:06}"),
        };
        let clock = format!("{:02}:{:02}:{:02}{frac}", self.hours, self.minutes, self.seconds);
        let date = format!("{:04}-{:02}-{:02}", self.year, self.month, self.day);
        match kind {
            "TIME" => format!("{}{clock}", if self.negative { "-" } else { "" }),
            "DATE" => date,
            _ => format!("{date} {clock}"),
        }
    }
}

fn pg_cell(row: &PgRow, i: usize) -> Value {
    if let Some(array) = pg_array(row, i) {
        return array.map(Value::String).unwrap_or(Value::Null);
    }
    cascade!(row, i;
        bool => Value::Bool,
        i16 => |v| int(v as i128),
        i32 => |v| int(v as i128),
        i64 => |v| int(v as i128),
        f32 => |v| float(v as f64),
        f64 => float,
        Decimal => |d| Value::String(d.to_string()),
        String => Value::String,
        uuid::Uuid => |u| Value::String(u.to_string()),
        NaiveDateTime => |d| Value::String(d.to_string()),
        DateTime<Utc> => |d| Value::String(d.to_rfc3339()),
        NaiveDate => |d| Value::String(d.to_string()),
        NaiveTime => |d| Value::String(d.to_string()),
        serde_json::Value => |j| Value::String(j.to_string()),
        Vec<u8> => blob,
    )
}

/// A one-dimensional array column, as Postgres writes it in text (`{a,"b c",NULL}`, valid input
/// for the same array type): `None` if the column isn't one, `Some(None)` for a NULL array.
/// sqlx reads arrays in the binary format, which the generic fallbacks can't make sense of.
pub(crate) fn pg_array(row: &PgRow, i: usize) -> Option<Option<String>> {
    macro_rules! arrays {
        ($($t:ty => $text:expr),+ $(,)?) => {
            $(
                if let Ok(v) = row.try_get::<Option<Vec<Option<$t>>>, _>(i) {
                    return Some(v.map(|items| pg_array_literal(items, $text)));
                }
            )+
        };
    }
    arrays!(
        String => |s| s,
        i64 => |n| n.to_string(),
        i32 => |n| n.to_string(),
        i16 => |n| n.to_string(),
        f64 => |n| n.to_string(),
        f32 => |n| n.to_string(),
        bool => |b| if b { "t".into() } else { "f".into() },
        Decimal => |d| d.to_string(),
        uuid::Uuid => |u| u.to_string(),
        NaiveDate => |d| d.to_string(),
        NaiveDateTime => |d| d.to_string(),
        DateTime<Utc> => |d| d.to_rfc3339(),
        NaiveTime => |d| d.to_string(),
        serde_json::Value => |j| j.to_string(),
    );
    None
}

fn pg_array_literal<T>(items: Vec<Option<T>>, text: impl Fn(T) -> String) -> String {
    let items: Vec<String> = items
        .into_iter()
        .map(|item| match item {
            None => "NULL".into(),
            Some(v) => {
                let s = text(v);
                let plain = !s.is_empty()
                    && !s.eq_ignore_ascii_case("null")
                    && !s.chars().any(|c| c.is_whitespace() || matches!(c, '{' | '}' | ',' | '"' | '\\'));
                if plain { s } else { format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")) }
            }
        })
        .collect();
    format!("{{{}}}", items.join(","))
}

fn quote_mysql(ident: &str) -> String {
    format!("`{}`", ident.replace('`', "``"))
}

fn quote_ansi(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgres_array_literals() {
        let items = ["a", "", "b c", r#"q"\{"#, "NULL"].map(|s| Some(s.to_owned()));
        let v = pg_array_literal([vec![items[0].clone(), None], items[1..].to_vec()].concat(), |s| s);
        assert_eq!(v, r#"{a,NULL,"","b c","q\"\\{","NULL"}"#);
        assert_eq!(pg_array_literal::<i32>(vec![], |n| n.to_string()), "{}");
    }

    pub(super) fn sqlite_cfg(path: &std::path::Path) -> ConnectionConfig {
        ConnectionConfig {
            id: "t".into(),
            name: "t".into(),
            kind: DbKind::Sqlite,
            host: String::new(),
            port: 0,
            user: String::new(),
            database: None,
            file_path: Some(path.to_string_lossy().into_owned()),
            ssh: None,
            color: None,
            docker_container: None,
            ssl_mode: Default::default(),
            ssl_ca: None,
            ssl_cert: None,
            ssl_key: None,
            folder: None,
            uri: None,
            auth_source: None,
            sqlite_ssh: None,
        }
    }

    #[tokio::test]
    async fn sqlite_script_and_introspection() {
        let dir = std::env::temp_dir().join(format!("rustgrip-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let session = Session::open(&sqlite_cfg(&dir.join("t.db")), None, None).await.unwrap();
        assert!(session.version.starts_with("SQLite"));

        let r = session
            .execute(
                "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL, avatar BLOB);
                 INSERT INTO users (name, score, avatar) VALUES ('ada', 9.5, x'00FF'), ('linus', NULL, NULL);
                 SELECT id, name, score, avatar FROM users ORDER BY id;
                 SELECT 9007199254740993 AS big;"
                    .into(),
                None,
            )
            .await;
        assert_eq!(r.error, None);
        assert_eq!(r.results.len(), 4, "one result per statement");
        assert_eq!(r.results[1].rows_affected, 2);
        let sel = &r.results[2];
        assert_eq!(sel.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id", "name", "score", "avatar"]);
        assert_eq!(
            sel.rows[0],
            vec![Value::from(1), Value::from("ada"), Value::from(9.5), Value::from("0x00FF (2 bytes)")]
        );
        assert_eq!(sel.rows[1][2], Value::Null);
        assert_eq!(r.results[3].rows[0][0], Value::from("9007199254740993"), "unsafe JS ints become strings");

        // A never-ending query is interrupted by cancel() from another task.
        let session = std::sync::Arc::new(session);
        let runner = {
            let s = session.clone();
            tokio::spawn(async move {
                s.execute(
                    "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c".into(),
                    None,
                )
                .await
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        session.cancel().await.unwrap();
        let cancelled =
            tokio::time::timeout(std::time::Duration::from_secs(5), runner).await.expect("cancel works").unwrap();
        assert!(cancelled.error.unwrap().to_lowercase().contains("interrupt"));
        // The console stays usable afterwards.
        assert!(session.execute("SELECT 1".into(), None).await.error.is_none());

        let err = session.execute("SELECT 1; SELECT * FROM nope;".into(), None).await;
        assert_eq!(err.results.len(), 1, "results before the failing statement are kept");
        assert!(err.error.unwrap().contains("nope"));

        assert_eq!(session.namespaces().await.unwrap(), ["main"]);
        let tables = session.tables("main").await.unwrap();
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].name, "users");
        let cols = session.columns("main", "users").await.unwrap();
        assert!(cols[0].primary_key);
        assert!(!cols[1].nullable);
        assert_eq!(cols[2].data_type, "REAL");

        session.close().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod edit_tests {
    use super::*;

    #[tokio::test]
    async fn sqlite_table_page_and_cell_edits() {
        let dir = std::env::temp_dir().join(format!("rustgrip-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = super::tests::sqlite_cfg(&dir.join("t.db"));
        cfg.id = "e".into();
        let s = Session::open(&cfg, None, None).await.unwrap();
        s.execute(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, n INTEGER);
             INSERT INTO t (name, n) VALUES ('a', 1), ('b', 2), ('c', 3);"
                .into(),
            None,
        )
        .await;

        let page = |filter: Option<&str>| TableQuery {
            namespace: "main".into(),
            table: "t".into(),
            filter: filter.map(Into::into),
            order_by: Some(OrderBy { column: "id".into(), desc: true }),
            limit: 2,
            offset: 0,
        };
        let p = s.fetch_table(page(None)).await.unwrap();
        assert_eq!(p.total, Some(3));
        assert_eq!(p.result.rows.len(), 2);
        assert_eq!(p.result.rows[0][1], Value::from("c"), "ordered desc");

        let empty = s.fetch_table(page(Some("n > 100"))).await.unwrap();
        assert_eq!(empty.total, Some(0));
        assert_eq!(empty.result.columns.len(), 3, "headers even without rows");

        let key = |id: &str| vec![KeyValue { column: "id".into(), value: Some(id.into()) }];
        let edit = |id: &str, col: &str, v: Option<&str>| CellEdit {
            key: key(id),
            column: col.into(),
            value: v.map(Into::into),
        };
        let updates = |u: Vec<CellEdit>| TableChanges { updates: u, ..Default::default() };
        assert_eq!(
            s.apply_changes("main", "t", updates(vec![edit("1", "name", Some("z")), edit("2", "n", None)]))
                .await
                .unwrap(),
            2
        );

        // Second edit targets a missing row: the whole batch must roll back.
        let err = s
            .apply_changes("main", "t", updates(vec![edit("3", "name", Some("x")), edit("99", "name", Some("y"))]))
            .await;
        assert!(err.is_err());

        let r = s.execute("SELECT name, n FROM t ORDER BY id".into(), None).await;
        let rows = &r.results[0].rows;
        assert_eq!(rows[0][0], Value::from("z"));
        assert_eq!(rows[1][1], Value::Null);
        assert_eq!(rows[2][0], Value::from("c"), "rolled back");

        // Insert (one with explicit values, one all-DEFAULT) + delete, together.
        let kv = |c: &str, v: Option<&str>| KeyValue { column: c.into(), value: v.map(Into::into) };
        let changes = TableChanges {
            deletes: vec![key("2")],
            inserts: vec![vec![kv("name", Some("new")), kv("n", Some("42"))], vec![]],
            ..Default::default()
        };
        assert_eq!(s.apply_changes("main", "t", changes).await.unwrap(), 3);
        let r = s.execute("SELECT id, name, n FROM t ORDER BY id".into(), None).await;
        let ids: Vec<_> = r.results[0].rows.iter().map(|r| r[0].clone()).collect();
        assert_eq!(
            ids,
            [Value::from(1), Value::from(3), Value::from(4), Value::from(5)],
            "row 2 deleted, ids auto-assigned"
        );
        assert_eq!(r.results[0].rows[2][1], Value::from("new"));
        assert_eq!(r.results[0].rows[3][1], Value::Null);

        // Deleting a missing row rolls back the insert done in the same batch.
        let bad = TableChanges {
            deletes: vec![key("99")],
            inserts: vec![vec![kv("name", Some("ghost"))]],
            ..Default::default()
        };
        assert!(s.apply_changes("main", "t", bad).await.is_err());
        let r = s.execute("SELECT COUNT(*) FROM t WHERE name = 'ghost'".into(), None).await;
        assert_eq!(r.results[0].rows[0][0], Value::from(0));

        // Relations and indexes.
        s.execute(
            "CREATE TABLE owner (id INTEGER PRIMARY KEY, code TEXT UNIQUE);
             CREATE TABLE pet (id INTEGER PRIMARY KEY, owner_id INTEGER REFERENCES owner(id) ON DELETE CASCADE,
                               a INTEGER, b INTEGER, FOREIGN KEY (a, b) REFERENCES t(id, n));
             CREATE INDEX pet_ab ON pet (a, b);"
                .into(),
            None,
        )
        .await;
        let meta = s.table_meta("main", "pet").await.unwrap();
        assert_eq!(meta.foreign_keys.len(), 2);
        let to_owner = meta.foreign_keys.iter().find(|f| f.ref_table == "owner").unwrap();
        assert_eq!((to_owner.columns.clone(), to_owner.on_delete.as_str()), (vec!["owner_id".to_string()], "CASCADE"));
        let composite = meta.foreign_keys.iter().find(|f| f.ref_table == "t").unwrap();
        assert_eq!(composite.columns, ["a", "b"]);
        assert_eq!(composite.ref_columns, ["id", "n"]);
        assert_eq!(meta.indexes.iter().find(|i| i.name == "pet_ab").unwrap().columns, ["a", "b"]);
        let owner = s.table_meta("main", "owner").await.unwrap();
        assert_eq!(owner.referenced_by.len(), 1, "pet -> owner seen from owner");

        let graph = s.schema_graph("main").await.unwrap();
        let names: Vec<_> = graph.tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["owner", "pet", "t"]);
        assert!(graph.tables[1].columns.iter().any(|c| c.name == "owner_id" && c.nullable));
        assert!(graph.tables[0].columns[0].primary_key);
        assert_eq!(graph.foreign_keys.len(), 2, "pet -> owner and pet -> t");
        assert_eq!(owner.referenced_by[0].table, "pet");
        assert!(owner.indexes.iter().any(|i| i.unique && i.columns == ["code"]));

        // The exact SQL the structure editor generates for SQLite: relation on a new column + unique index.
        s.run_ddl(vec![
            r#"ALTER TABLE "main"."owner" ADD COLUMN "pet_id" INTEGER REFERENCES "pet" ("id") ON DELETE SET NULL"#
                .into(),
            r#"CREATE UNIQUE INDEX "main"."uq_owner_code_pet_id" ON "owner" ("code", "pet_id")"#.into(),
        ])
        .await
        .unwrap();
        let owner = s.table_meta("main", "owner").await.unwrap();
        assert_eq!(owner.foreign_keys[0].on_delete, "SET NULL");
        assert!(owner.indexes.iter().any(|i| i.name == "uq_owner_code_pet_id" && i.unique));

        // Structure change: add + rename a column, in one transaction.
        s.run_ddl(vec![
            "ALTER TABLE \"main\".\"t\" ADD COLUMN \"flag\" INTEGER NOT NULL DEFAULT 7".into(),
            "ALTER TABLE \"main\".\"t\" RENAME COLUMN \"n\" TO \"qty\"".into(),
        ])
        .await
        .unwrap();
        let cols = s.columns("main", "t").await.unwrap();
        assert_eq!(cols.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id", "name", "qty", "flag"]);
        assert_eq!(cols[3].default.as_deref(), Some("7"));
        // A failing statement rolls back the ones before it.
        let err = s
            .run_ddl(vec!["ALTER TABLE t ADD COLUMN x TEXT".into(), "ALTER TABLE nope ADD COLUMN y TEXT".into()])
            .await;
        assert!(err.unwrap_err().to_string().contains("Statement 2"));
        assert_eq!(s.columns("main", "t").await.unwrap().len(), 4);

        s.close().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod value_tests {
    use super::*;

    #[test]
    fn integers_beyond_js_safe_range_become_strings() {
        let safe = (1i128 << 53) - 1;
        assert_eq!(int(safe), Value::from(safe as i64));
        assert_eq!(int(-safe), Value::from(-safe as i64));
        assert_eq!(int(safe + 1), Value::from("9007199254740992"));
        assert_eq!(int(-safe - 1), Value::from("-9007199254740992"));
        assert_eq!(int(u64::MAX as i128), Value::from("18446744073709551615"));
    }

    #[test]
    fn non_finite_floats_become_strings() {
        assert_eq!(float(1.25), Value::from(1.25));
        assert_eq!(float(f64::NAN), Value::from("NaN"));
        assert_eq!(float(f64::INFINITY), Value::from("inf"));
    }

    #[test]
    fn mysql_temporals_read_the_same_from_both_protocols() {
        let read = |b: &[u8], kind: &str| MyTemporal::read(b, kind == "TIME").map(|t| t.to_text(kind));
        // TIME: past 24 h, negative, fractions; binary is sign, days, h, m, s, micros.
        let mut neg = vec![12, 1, 0, 0, 0, 0, 1, 2, 3];
        neg.extend(500_000u32.to_le_bytes());
        for (text, binary) in [
            ("25:00:00", vec![8, 0, 1, 0, 0, 0, 1, 0, 0]),
            ("-838:59:59", vec![8, 1, 34, 0, 0, 0, 22, 59, 59]),
            ("-01:02:03.500000", neg),
            ("00:00:00", vec![0]),
        ] {
            assert_eq!(read(text.as_bytes(), "TIME"), read(&binary, "TIME"), "{text}");
        }
        assert_eq!(read(b"25:00:00", "TIME").as_deref(), Some("25:00:00"));
        assert_eq!(read(b"-01:02:03.500000", "TIME").as_deref(), Some("-01:02:03.500"));
        assert_eq!(read(b"10:00:00.000125", "TIME").as_deref(), Some("10:00:00.000125"));
        // Dates: zero dates, as chrono writes the valid ones.
        assert_eq!(read(b"0000-00-00", "DATE").as_deref(), Some("0000-00-00"));
        assert_eq!(read(&[0], "DATE").as_deref(), Some("0000-00-00"));
        assert_eq!(read(&[4, 0xE8, 0x07, 2, 29], "DATE").as_deref(), Some("2024-02-29"));
        let mut dt = vec![11, 0xE8, 0x07, 2, 29, 10, 0, 0];
        dt.extend(250_000u32.to_le_bytes());
        assert_eq!(read(&dt, "DATETIME").as_deref(), Some("2024-02-29 10:00:00.250"));
        assert_eq!(read(b"2024-02-29 10:00:00.250000", "DATETIME").as_deref(), Some("2024-02-29 10:00:00.250"));
        assert_eq!(read(&[0], "DATETIME").as_deref(), Some("0000-00-00 00:00:00"));
        assert_eq!(read(b"0000-00-00 00:00:00.000000", "TIMESTAMP").as_deref(), Some("0000-00-00 00:00:00"));
        assert_eq!(
            chrono::NaiveDateTime::parse_from_str("2024-02-29 10:00:00.25", "%Y-%m-%d %H:%M:%S%.f")
                .unwrap()
                .to_string(),
            "2024-02-29 10:00:00.250",
            "the text chrono gives the valid ones"
        );
        assert_eq!(read(b"garbage", "DATE"), None);
    }

    #[test]
    fn blobs_show_as_text_or_hex() {
        assert_eq!(blob(b"hello\nworld".to_vec()), Value::from("hello\nworld"), "printable UTF-8 stays text");
        assert_eq!(blob(vec![0, 1, 0xFF]), Value::from("0x0001FF (3 bytes)"));
        let long = blob(vec![0xAB; 40]);
        assert_eq!(long, Value::String(format!("0x{}… (40 bytes)", "AB".repeat(32))), "hex capped at 32 bytes");
    }

    #[test]
    fn text_of_json_values() {
        assert_eq!(text(Value::Null), None);
        assert_eq!(text(Value::from("a")), Some("a".into()));
        assert_eq!(text(Value::from(42)), Some("42".into()));
        assert_eq!(text(Value::from(true)), Some("true".into()));
    }

    #[test]
    fn tls_settings() {
        let mut cfg = super::tests::sqlite_cfg(std::path::Path::new("x.db"));
        assert_eq!(cfg.ssl_mode, SslMode::Prefer, "connections saved before TLS settings keep the old behaviour");
        cfg.ssl_mode = SslMode::VerifyFull;
        assert_eq!(tls_mode(&cfg, false).unwrap(), SslMode::VerifyFull);
        assert!(tls_mode(&cfg, true).unwrap_err().to_string().contains("Verify CA"));
        cfg.ssl_mode = SslMode::VerifyCa;
        assert_eq!(tls_mode(&cfg, true).unwrap(), SslMode::VerifyCa);
        assert_eq!(ssl_ca(&cfg), None);
        cfg.ssl_ca = Some("  ".into());
        assert_eq!(ssl_ca(&cfg), None);
        cfg.ssl_ca = Some(" /etc/ca.pem ".into());
        assert_eq!(ssl_ca(&cfg), Some("/etc/ca.pem"));
        let parsed: ConnectionConfig =
            serde_json::from_str(r#"{"name":"p","kind":"postgres","sslMode":"verify-full"}"#).unwrap();
        assert_eq!(parsed.ssl_mode, SslMode::VerifyFull);
    }

    #[test]
    fn client_certificates() {
        let dir = std::env::temp_dir().join(format!("rustgrip-mtls-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, body: &str| {
            let p = dir.join(name);
            std::fs::write(&p, body).unwrap();
            p.to_string_lossy().into_owned()
        };
        let cert = file("client.crt", "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n");
        let key = file("client.key", "-----BEGIN PRIVATE KEY-----\nMIIE\n-----END PRIVATE KEY-----\n");
        let mut cfg = super::tests::sqlite_cfg(std::path::Path::new("x.db"));
        cfg.kind = DbKind::Postgres;
        assert!(client_identity(&cfg).unwrap().is_none(), "no client certificate by default");

        cfg.ssl_cert = Some(cert.clone());
        assert!(client_identity(&cfg).err().unwrap().to_string().contains("choose the client key too"));
        cfg.ssl_cert = Some(" ".into());
        cfg.ssl_key = Some(key.clone());
        assert!(client_identity(&cfg).err().unwrap().to_string().contains("choose the client certificate too"));
        cfg.ssl_cert = Some(format!(" {cert} "));
        let id = client_identity(&cfg).unwrap().unwrap();
        assert!(id.cert.starts_with(b"-----BEGIN CERTIFICATE-----"));
        assert!(id.key.starts_with(b"-----BEGIN PRIVATE KEY-----"));

        // Option building, for both server kinds: the PEM goes inline, read once here.
        let pg = format!("{:?}", pg_options(&cfg, "db", 5432, "", None, false).unwrap());
        assert!(pg.contains("ssl_client_cert: Some(Inline(") && pg.contains("ssl_client_key: Some(Inline("), "{pg}");
        cfg.kind = DbKind::Mariadb;
        cfg.ssl_mode = SslMode::VerifyCa;
        let my = mysql_options(&cfg, "db", 3306, "", Some("app"), true).unwrap();
        assert!(matches!(my.get_ssl_mode(), MySqlSslMode::VerifyCa));
        let my = format!("{my:?}");
        assert!(my.contains("ssl_client_cert: Some(Inline(") && my.contains("ssl_client_key: Some(Inline("), "{my}");
        cfg.ssl_mode = SslMode::Disable;
        assert!(client_identity(&cfg).unwrap().is_none(), "nothing to send without TLS");
        let my = format!("{:?}", mysql_options(&cfg, "db", 3306, "", None, false).unwrap());
        assert!(my.contains("ssl_client_cert: None"), "{my}");
        cfg.ssl_mode = SslMode::Require;

        // Files rustls can't use get a clear message before connecting.
        cfg.ssl_key = Some(dir.join("missing.key").to_string_lossy().into_owned());
        assert!(client_identity(&cfg).err().unwrap().to_string().starts_with("Can't read the client key "));
        cfg.ssl_key =
            Some(file("enc.key", "-----BEGIN ENCRYPTED PRIVATE KEY-----\nMIIF\n-----END ENCRYPTED PRIVATE KEY-----\n"));
        assert!(client_identity(&cfg).err().unwrap().to_string().contains("protected by a passphrase"));
        cfg.ssl_key = Some(file(
            "legacy.key",
            "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,00\n\nMIIE\n-----END RSA PRIVATE KEY-----\n",
        ));
        assert!(client_identity(&cfg).err().unwrap().to_string().contains("protected by a passphrase"));
        cfg.ssl_key = Some(cert.clone());
        assert!(
            client_identity(&cfg).err().unwrap().to_string().ends_with("isn't a PEM private key (PKCS#8, RSA or EC)")
        );
        cfg.ssl_key = Some(key.clone());
        cfg.ssl_cert = Some(key.clone());
        assert!(client_identity(&cfg).err().unwrap().to_string().contains("isn't a PEM certificate"));
        cfg.ssl_cert = Some(cert);
        let _ = std::fs::remove_dir_all(dir);

        // TLS failures caused by the certificate are put into words.
        let mismatch = sqlx::Error::Tls("keys may not be consistent: KeyMismatch".into());
        assert_eq!(tls_error(&cfg, mismatch).to_string(), "The client key doesn't match the client certificate");
        let alert =
            sqlx::Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, "received fatal alert: UnknownCA"));
        assert_eq!(tls_error(&cfg, alert).to_string(), "The server rejected the client certificate (UnknownCA)");
        let other = sqlx::Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "received fatal alert: HandshakeFailure",
        ));
        assert!(tls_error(&cfg, other).to_string().ends_with("received fatal alert: HandshakeFailure"));
        cfg.ssl_cert = None;
        let mismatch = sqlx::Error::Tls("keys may not be consistent: KeyMismatch".into());
        assert!(tls_error(&cfg, mismatch).to_string().contains("KeyMismatch"), "no client certificate, no rewording");
    }

    #[test]
    fn identifiers_are_quoted_and_escaped() {
        assert_eq!(quote_mysql("users"), "`users`");
        assert_eq!(quote_mysql("we`ird"), "`we``ird`");
        assert_eq!(quote_ansi("users"), "\"users\"");
        assert_eq!(quote_ansi("say \"hi\""), "\"say \"\"hi\"\"\"");
    }
}
