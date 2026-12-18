mod clickhouse_db;
mod config;
mod db;
mod docker;
mod error;
mod mongo_bridge;
mod mongo_db;
mod mongo_shell;
mod redis_cmd;
mod redis_db;
mod tls;
mod tunnel;
mod ui_state;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{Manager, State};
use tokio::sync::{Mutex, RwLock};

use clickhouse_db::ClickHouseSession;
use config::{ConnectionConfig, Secrets, Store};
use db::{ColumnInfo, SchemaGraph, Session, TableChanges, TableInfo, TableMeta, TablePage, TableQuery};
use error::{Error, Result};
use mongo_db::MongoSession;
use redis_db::RedisSession;

struct AppState {
    store: Mutex<Store>,
    sessions: RwLock<HashMap<String, Live>>,
    /// Files the user chose in a dialog opened by `pick_file`, and what for. The file
    /// commands only touch these, so script running in the WebView can't name its own paths.
    files: std::sync::Mutex<HashSet<(PathBuf, Access)>>,
    /// Consoles, history, favorites, preferences (see ui_state.rs).
    ui: ui_state::UiState,
}

/// A live connection: SQL (db.rs), Redis (redis_db.rs), MongoDB (mongo_db.rs) or ClickHouse
/// (clickhouse_db.rs), separate families.
#[derive(Clone)]
enum Live {
    Sql(Arc<Session>),
    Redis(Arc<RedisSession>),
    Mongo(Arc<MongoSession>),
    ClickHouse(Arc<ClickHouseSession>),
}

impl Live {
    fn version(&self) -> String {
        match self {
            Live::Sql(s) => s.version.clone(),
            Live::Redis(r) => r.version.clone(),
            Live::Mongo(m) => m.version.clone(),
            Live::ClickHouse(c) => c.version.clone(),
        }
    }

    async fn close(&self) {
        match self {
            Live::Sql(s) => s.close().await,
            Live::Redis(r) => r.close().await,
            Live::Mongo(m) => m.close().await,
            Live::ClickHouse(c) => c.close().await,
        }
    }

    /// Schemas / databases for the tree; a Redis server's databases by index.
    async fn namespaces(&self) -> Result<Vec<String>> {
        match self {
            Live::Sql(s) => s.namespaces().await,
            Live::Redis(r) => Ok(r.databases().await?.into_iter().map(|d| d.index.to_string()).collect()),
            Live::Mongo(m) => Ok(m.databases().await?.into_iter().map(|d| d.name).collect()),
            Live::ClickHouse(c) => c.databases().await,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Access {
    Read,
    Write,
}

impl AppState {
    /// The SQL session of a connection. The SQL-only commands (tables, data editor, dumps...)
    /// answer a Redis connection with an error rather than reaching for a session it hasn't got.
    async fn session(&self, id: &str) -> Result<Arc<Session>> {
        match self.sessions.read().await.get(id) {
            Some(Live::Sql(s)) => Ok(s.clone()),
            Some(Live::Redis(_)) => Err(Error::msg("This is a Redis connection: SQL features don't apply to it")),
            Some(Live::Mongo(_)) => Err(Error::msg("This is a MongoDB connection: SQL features don't apply to it")),
            Some(Live::ClickHouse(_)) => Err(Error::msg("This feature doesn't support ClickHouse yet")),
            None => Err(Error::msg("Not connected")),
        }
    }

    async fn redis(&self, id: &str) -> Result<Arc<RedisSession>> {
        match self.sessions.read().await.get(id) {
            Some(Live::Redis(r)) => Ok(r.clone()),
            Some(_) => Err(Error::msg("This isn't a Redis connection")),
            None => Err(Error::msg("Not connected")),
        }
    }

    async fn mongo(&self, id: &str) -> Result<Arc<MongoSession>> {
        match self.sessions.read().await.get(id) {
            Some(Live::Mongo(m)) => Ok(m.clone()),
            Some(_) => Err(Error::msg("This isn't a MongoDB connection")),
            None => Err(Error::msg("Not connected")),
        }
    }

    fn grant(&self, path: PathBuf, access: Access) {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).insert((path, access));
    }

    fn check(&self, path: &str, access: Access) -> Result<()> {
        let files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        if files.contains(&(Path::new(path).to_path_buf(), access)) {
            Ok(())
        } else {
            Err(Error::msg("RustGrip only reads and writes files chosen in its file dialogs"))
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConnectInfo {
    version: String,
    namespaces: Vec<String>,
    tunnel_port: Option<u16>,
}

/// The host keys remembered for an SSH server and its jump host.
async fn known_hosts(state: &AppState, ssh: &config::SshConfig) -> (tunnel::HostKeys, String, Option<String>) {
    let (server_id, jump_id) = tunnel::known_host_ids(ssh);
    let store = state.store.lock().await;
    let known = tunnel::HostKeys {
        server: store.known_host(&server_id),
        jump: jump_id.as_deref().and_then(|id| store.known_host(id)),
    };
    (known, server_id, jump_id)
}

/// Trust on first use: remembers the host keys seen for hosts not known yet.
async fn trust_hosts(
    state: &AppState,
    (known, server_id, jump_id): (tunnel::HostKeys, String, Option<String>),
    seen: tunnel::HostKeys,
) -> Result<()> {
    let mut store = state.store.lock().await;
    for (id, known, seen) in [(Some(server_id), known.server, seen.server), (jump_id, known.jump, seen.jump)] {
        if let (Some(id), None, Some(fingerprint)) = (id, known, seen) {
            store.trust_host(id, fingerprint)?;
        }
    }
    Ok(())
}

/// SQLite over SSH: connects and checks the remote file (see db/sqlite_ssh.rs).
async fn open_remote(
    state: &AppState,
    cfg: &ConnectionConfig,
    secrets: &Secrets,
    test: bool,
) -> Result<db::sqlite_ssh::Opened> {
    let ssh = cfg.ssh.as_ref().ok_or_else(|| Error::msg("SQLite over SSH needs the SSH server's settings"))?;
    let hosts = known_hosts(state, ssh).await;
    let opened = db::sqlite_ssh::Remote::open(cfg, secrets, hosts.0.clone(), test).await?;
    trust_hosts(state, hosts, opened.seen.clone()).await?;
    Ok(opened)
}

/// Opens the SSH tunnel if configured, then the DB session.
async fn open_session(state: &AppState, cfg: &ConnectionConfig, secrets: &Secrets) -> Result<(Live, Option<u16>)> {
    if cfg.is_remote_sqlite() {
        let opened = open_remote(state, cfg, secrets, false).await?;
        if opened.created {
            state.store.lock().await.sqlite_created(&cfg.id)?;
        }
        let remote = opened.remote.ok_or_else(|| Error::msg("The remote database wasn't opened"))?;
        return Ok((Live::Sql(Arc::new(Session::from_remote(remote))), None));
    }
    let mut tunnel_port = None;
    let tunnel = match &cfg.ssh {
        Some(ssh) => {
            let hosts = known_hosts(state, ssh).await;
            // MongoDB: the URI's first host when there's one.
            let (remote_host, remote_port) = match cfg.kind {
                config::DbKind::Mongo => mongo_db::tunnel_target(cfg)?,
                config::DbKind::Clickhouse => clickhouse_db::target(cfg),
                _ => (cfg.host.clone(), if cfg.port == 0 { cfg.kind.default_port() } else { cfg.port }),
            };
            let (t, seen) = tunnel::open(ssh, secrets, hosts.0.clone(), &remote_host, remote_port).await?;
            trust_hosts(state, hosts, seen).await?;
            tunnel_port = Some(t.local_port);
            Some(t)
        }
        None => None,
    };
    let session = match cfg.kind {
        config::DbKind::Redis => {
            Live::Redis(Arc::new(RedisSession::open(cfg, secrets.password.as_deref(), tunnel).await?))
        }
        config::DbKind::Mongo => {
            Live::Mongo(Arc::new(MongoSession::open(cfg, secrets.password.as_deref(), tunnel).await?))
        }
        config::DbKind::Clickhouse => {
            Live::ClickHouse(Arc::new(ClickHouseSession::open(cfg, secrets.password.as_deref(), tunnel).await?))
        }
        _ => Live::Sql(Arc::new(Session::open(cfg, secrets.password.as_deref(), tunnel).await?)),
    };
    Ok((session, tunnel_port))
}

/// The client certificate and key are read when connecting: like the file commands, only
/// files the user picked in a file dialog, or that a saved connection already uses.
/// The files a connection reads (TLS CA, client certificate and key, SSH keys) must have been
/// picked in a file dialog, or be used by a saved connection already. An SSH key may also be
/// typed when it's in the user's `~/.ssh` folder.
async fn check_client_files(state: &AppState, cfg: &ConnectionConfig) -> Result<()> {
    let store = state.store.lock().await;
    for file in config::client_files(cfg) {
        if store.has_client_file(file.path) || (file.ssh_key && in_ssh_folder(file.path)) {
            continue;
        }
        state.check(file.path, Access::Read).map_err(|e| {
            if file.ssh_key {
                Error::msg(format!("Choose the SSH key {} with Browse (or put it in your .ssh folder)", file.path))
            } else {
                e
            }
        })?;
    }
    Ok(())
}

/// Whether `path` names a file inside `~/.ssh` (links and `..` resolved).
fn in_ssh_folder(path: &str) -> bool {
    let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) else {
        return false;
    };
    inside(&Path::new(&home).join(".ssh"), &tunnel::expand_home(path))
}

/// Whether the existing file `file` is inside the existing folder `dir`.
fn inside(dir: &Path, file: &Path) -> bool {
    let (Ok(dir), Ok(file)) = (dir.canonicalize(), file.canonicalize()) else {
        return false;
    };
    file.starts_with(&dir) && file != dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_ssh_key_must_be_inside_the_ssh_folder() {
        let root = std::env::temp_dir().join(format!("rustgrip-ssh-{}", uuid::Uuid::new_v4()));
        let ssh = root.join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("id_ed25519"), "key").unwrap();
        std::fs::write(root.join("secret.txt"), "not a key").unwrap();
        assert!(inside(&ssh, &ssh.join("id_ed25519")));
        assert!(!inside(&ssh, &ssh.join("../secret.txt")), "`..` leaves the folder");
        assert!(!inside(&ssh, &root.join("secret.txt")));
        assert!(!inside(&ssh, &ssh), "the folder itself");
        assert!(!inside(&ssh, &ssh.join("missing")), "a file that doesn't exist");
        let _ = std::fs::remove_dir_all(root);
    }
}

fn secrets_for(cfg: &ConnectionConfig, given: Secrets) -> Secrets {
    if cfg.id.is_empty() { given } else { config::resolve_secrets(&cfg.id, given) }
}

#[tauri::command]
async fn list_connections(state: State<'_, AppState>) -> Result<Vec<ConnectionConfig>> {
    Ok(state.store.lock().await.list())
}

#[tauri::command]
async fn save_connection(
    state: State<'_, AppState>,
    mut config: ConnectionConfig,
    mut secrets: Secrets,
) -> Result<ConnectionConfig> {
    check_client_files(&state, &config).await?;
    config::take_uri_credentials(&mut config, &mut secrets);
    state.store.lock().await.upsert(config, &secrets)
}

#[tauri::command]
async fn delete_connection(state: State<'_, AppState>, id: String) -> Result<()> {
    if let Some(s) = state.sessions.write().await.remove(&id) {
        s.close().await;
    }
    state.store.lock().await.remove(&id)
}

#[tauri::command]
async fn load_ui_state(state: State<'_, AppState>) -> Result<Option<String>> {
    state.ui.load().await
}

#[tauri::command]
async fn save_ui_state(state: State<'_, AppState>, data: String) -> Result<()> {
    state.ui.save(&data).await
}

#[tauri::command]
async fn list_folders(state: State<'_, AppState>) -> Result<Vec<String>> {
    Ok(state.store.lock().await.folders())
}

#[tauri::command]
async fn add_folder(state: State<'_, AppState>, name: String) -> Result<String> {
    state.store.lock().await.add_folder(&name)
}

#[tauri::command]
async fn rename_folder(state: State<'_, AppState>, from: String, to: String) -> Result<String> {
    state.store.lock().await.rename_folder(&from, &to)
}

#[tauri::command]
async fn delete_folder(state: State<'_, AppState>, name: String) -> Result<()> {
    state.store.lock().await.delete_folder(&name)
}

#[tauri::command]
async fn move_connection(state: State<'_, AppState>, id: String, folder: Option<String>) -> Result<ConnectionConfig> {
    state.store.lock().await.move_connection(&id, folder.as_deref())
}

#[tauri::command]
async fn test_connection(
    state: State<'_, AppState>,
    mut config: ConnectionConfig,
    mut secrets: Secrets,
) -> Result<String> {
    config::take_uri_credentials(&mut config, &mut secrets);
    check_client_files(&state, &config).await?;
    let secrets = secrets_for(&config, secrets);
    if config.is_remote_sqlite() {
        // Checks the binary and the file without creating nor keeping anything.
        return Ok(open_remote(&state, &config, &secrets, true).await?.summary);
    }
    let (session, _) = open_session(&state, &config, &secrets).await?;
    let version = session.version();
    session.close().await;
    Ok(version)
}

#[tauri::command]
async fn connect(state: State<'_, AppState>, id: String) -> Result<ConnectInfo> {
    if let Some(s) = state.sessions.read().await.get(&id).cloned() {
        return Ok(ConnectInfo { version: s.version(), namespaces: s.namespaces().await?, tunnel_port: None });
    }
    let cfg = state.store.lock().await.get(&id).ok_or_else(|| Error::msg("Unknown connection"))?;
    let secrets = config::resolve_secrets(&id, Secrets::default());
    let (session, tunnel_port) = open_session(&state, &cfg, &secrets).await?;
    let info = ConnectInfo { version: session.version(), namespaces: session.namespaces().await?, tunnel_port };
    state.sessions.write().await.insert(id, session);
    Ok(info)
}

#[tauri::command]
async fn disconnect(state: State<'_, AppState>, id: String) -> Result<()> {
    if let Some(s) = state.sessions.write().await.remove(&id) {
        s.close().await;
    }
    Ok(())
}

#[tauri::command]
async fn list_namespaces(state: State<'_, AppState>, id: String) -> Result<Vec<String>> {
    let live = state.sessions.read().await.get(&id).cloned().ok_or_else(|| Error::msg("Not connected"))?;
    live.namespaces().await
}

#[tauri::command]
async fn list_tables(state: State<'_, AppState>, id: String, namespace: String) -> Result<Vec<TableInfo>> {
    state.session(&id).await?.tables(&namespace).await
}

#[tauri::command]
async fn list_columns(
    state: State<'_, AppState>,
    id: String,
    namespace: String,
    table: String,
) -> Result<Vec<ColumnInfo>> {
    state.session(&id).await?.columns(&namespace, &table).await
}

#[tauri::command]
async fn execute(
    state: State<'_, AppState>,
    id: String,
    sql: String,
    namespace: Option<String>,
    bound: Option<Vec<db::params::BoundStatement>>,
    manual: Option<bool>,
) -> Result<db::tx::Executed> {
    Ok(state.session(&id).await?.execute_in(sql, bound, namespace, manual.unwrap_or(false)).await)
}

/// Whether the console session is in a transaction (None: unknown for now).
#[tauri::command]
async fn tx_state(state: State<'_, AppState>, id: String) -> Result<Option<db::tx::TxState>> {
    Ok(state.session(&id).await?.tx_state().await)
}

/// Commits (or rolls back) the console session's transaction.
#[tauri::command]
async fn end_transaction(state: State<'_, AppState>, id: String, commit: bool) -> Result<Option<db::tx::TxState>> {
    state.session(&id).await?.end_transaction(commit).await
}

/// Saves a console result's edits inside the console's transaction (see db::tx).
#[tauri::command]
async fn apply_console_changes(
    state: State<'_, AppState>,
    id: String,
    namespace: String,
    table: String,
    changes: TableChanges,
    manual: bool,
) -> Result<u64> {
    state.session(&id).await?.apply_in_console(&namespace, &table, changes, manual).await
}

/// The execution plan of one statement, run on the console's connection (`analyze`: EXPLAIN ANALYZE).
#[tauri::command]
async fn explain(
    state: State<'_, AppState>,
    id: String,
    sql: String,
    namespace: Option<String>,
    analyze: bool,
    bound: Option<db::params::BoundStatement>,
) -> Result<db::explain::ExplainOutput> {
    state.session(&id).await?.explain_with(sql, bound, namespace, analyze).await
}

/// The next rows of a console result that stopped at the row cap.
#[tauri::command]
async fn fetch_rows(state: State<'_, AppState>, id: String, cursor: u64, max: usize) -> Result<db::paging::ResultPage> {
    state.session(&id).await?.fetch_rows(cursor, max).await
}

/// Lets go of a console result's remaining rows (its console was closed).
#[tauri::command]
async fn release_rows(state: State<'_, AppState>, id: String, cursor: u64) -> Result<()> {
    if let Some(Live::Sql(s)) = state.sessions.read().await.get(&id) {
        s.release_rows(cursor);
    }
    Ok(())
}

#[tauri::command]
async fn fetch_table(state: State<'_, AppState>, id: String, query: TableQuery) -> Result<TablePage> {
    state.session(&id).await?.fetch_table(query).await
}

#[tauri::command]
async fn apply_changes(
    state: State<'_, AppState>,
    id: String,
    namespace: String,
    table: String,
    changes: TableChanges,
) -> Result<u64> {
    state.session(&id).await?.apply_changes(&namespace, &table, changes).await
}

#[tauri::command]
async fn schema_graph(state: State<'_, AppState>, id: String, namespace: String) -> Result<SchemaGraph> {
    state.session(&id).await?.schema_graph(&namespace).await
}

#[tauri::command]
async fn table_meta(state: State<'_, AppState>, id: String, namespace: String, table: String) -> Result<TableMeta> {
    state.session(&id).await?.table_meta(&namespace, &table).await
}

#[tauri::command]
async fn table_ddl(state: State<'_, AppState>, id: String, namespace: String, table: String) -> Result<String> {
    state.session(&id).await?.table_ddl(&namespace, &table).await
}

#[tauri::command]
async fn schema_snapshot(
    state: State<'_, AppState>,
    id: String,
    namespace: String,
) -> Result<db::snapshot::SchemaSnapshot> {
    state.session(&id).await?.schema_snapshot(&namespace).await
}

#[tauri::command]
async fn run_ddl(state: State<'_, AppState>, id: String, statements: Vec<String>) -> Result<()> {
    state.session(&id).await?.run_ddl(statements).await
}

#[tauri::command]
async fn sqlite_rebuild(
    state: State<'_, AppState>,
    id: String,
    namespace: String,
    table: String,
    spec: db::rebuild::RebuildSpec,
    apply: bool,
) -> Result<db::rebuild::RebuildPlan> {
    state.session(&id).await?.sqlite_rebuild(&namespace, &table, spec, apply).await
}

// ---- data compare (db/datacmp.rs) ---------------------------------------------

#[tauri::command]
async fn data_compare(
    state: State<'_, AppState>,
    source_id: String,
    target_id: String,
    request: db::datacmp::CompareRequest,
) -> Result<db::datacmp::CompareResult> {
    let (src, tgt) = (state.session(&source_id).await?, state.session(&target_id).await?);
    db::datacmp::compare(&source_id, src, &target_id, tgt, request).await
}

#[tauri::command]
fn data_compare_progress(job: u64) -> Option<db::datacmp::Progress> {
    db::datacmp::progress(job)
}

#[tauri::command]
fn data_compare_cancel(job: u64) {
    db::datacmp::cancel(job)
}

#[tauri::command]
fn data_compare_release(jobs: Vec<u64>) {
    db::datacmp::release(&jobs)
}

#[tauri::command]
fn data_compare_script(
    jobs: Vec<u64>,
    options: db::datacmp::ScriptOptions,
    header: Vec<String>,
) -> Result<db::datacmp::SyncScript> {
    db::datacmp::script(&jobs, options, &header)
}

#[tauri::command]
async fn data_compare_apply(
    state: State<'_, AppState>,
    target_id: String,
    jobs: Vec<u64>,
    options: db::datacmp::ScriptOptions,
) -> Result<u64> {
    let tgt = state.session(&target_id).await?;
    db::datacmp::apply(&target_id, &tgt, &jobs, options).await
}

/// The full sync script to a file picked in a save dialog, the tables compared again.
#[tauri::command]
async fn data_compare_save(
    state: State<'_, AppState>,
    jobs: Vec<u64>,
    options: db::datacmp::ScriptOptions,
    header: Vec<String>,
    path: String,
) -> Result<u64> {
    state.check(&path, Access::Write)?;
    let sessions = state
        .sessions
        .read()
        .await
        .iter()
        .filter_map(|(id, l)| if let Live::Sql(s) = l { Some((id.clone(), s.clone())) } else { None })
        .collect();
    db::datacmp::save_full(&sessions, &jobs, options, &header, &path).await
}

#[tauri::command]
async fn cancel_query(state: State<'_, AppState>, id: String) -> Result<()> {
    let live = state.sessions.read().await.get(&id).cloned().ok_or_else(|| Error::msg("Not connected"))?;
    match live {
        Live::Sql(s) => s.cancel().await,
        Live::Redis(r) => {
            r.cancel();
            Ok(())
        }
        Live::Mongo(m) => {
            m.cancel().await;
            Ok(())
        }
        // Nothing runs on a ClickHouse session but the tree's short requests yet.
        Live::ClickHouse(_) => Ok(()),
    }
}

// ---- MongoDB ---------------------------------------------------------------

#[tauri::command]
async fn mongo_databases(state: State<'_, AppState>, id: String) -> Result<Vec<mongo_db::DbInfo>> {
    state.mongo(&id).await?.databases().await
}

#[tauri::command]
async fn mongo_collections(state: State<'_, AppState>, id: String, db: String) -> Result<Vec<mongo_db::CollInfo>> {
    state.mongo(&id).await?.collections(&db).await
}

#[tauri::command]
async fn mongo_indexes(
    state: State<'_, AppState>,
    id: String,
    db: String,
    collection: String,
) -> Result<Vec<mongo_db::IndexInfo>> {
    state.mongo(&id).await?.indexes(&db, &collection).await
}

#[tauri::command]
async fn mongo_create_index(
    state: State<'_, AppState>,
    id: String,
    db: String,
    collection: String,
    keys: String,
    options: String,
) -> Result<String> {
    state.mongo(&id).await?.create_index(&db, &collection, &keys, &options).await
}

#[tauri::command]
async fn mongo_drop_index(
    state: State<'_, AppState>,
    id: String,
    db: String,
    collection: String,
    name: String,
) -> Result<()> {
    state.mongo(&id).await?.drop_index(&db, &collection, &name).await
}

#[tauri::command]
async fn mongo_find(
    state: State<'_, AppState>,
    id: String,
    request: mongo_db::FindRequest,
) -> Result<mongo_db::FindPage> {
    state.mongo(&id).await?.find(request).await
}

#[tauri::command]
async fn mongo_count(
    state: State<'_, AppState>,
    id: String,
    db: String,
    collection: String,
    filter: String,
) -> Result<u64> {
    state.mongo(&id).await?.count(&db, &collection, &filter).await
}

#[tauri::command]
async fn mongo_insert(
    state: State<'_, AppState>,
    id: String,
    db: String,
    collection: String,
    document: String,
) -> Result<String> {
    state.mongo(&id).await?.insert(&db, &collection, &document).await
}

#[tauri::command]
async fn mongo_replace(
    state: State<'_, AppState>,
    id: String,
    db: String,
    collection: String,
    original: String,
    document: String,
) -> Result<()> {
    state.mongo(&id).await?.replace(&db, &collection, &original, &document).await
}

#[tauri::command]
async fn mongo_delete(
    state: State<'_, AppState>,
    id: String,
    db: String,
    collection: String,
    doc_id: String,
) -> Result<()> {
    state.mongo(&id).await?.delete(&db, &collection, &doc_id).await
}

/// What the console would do with each statement (refuse, ask), before running them.
#[tauri::command]
fn mongo_check(text: String) -> Vec<mongo_db::StatementCheck> {
    mongo_db::check_text(&text)
}

#[tauri::command]
async fn mongo_run(
    state: State<'_, AppState>,
    id: String,
    db: String,
    text: String,
    confirmed: bool,
) -> Result<mongo_db::ConsoleRun> {
    Ok(state.mongo(&id).await?.run_console(db, text, confirmed).await)
}

#[tauri::command]
async fn mongo_more(state: State<'_, AppState>, id: String, cursor: u64) -> Result<mongo_db::MoreDocs> {
    state.mongo(&id).await?.more(cursor).await
}

#[tauri::command]
async fn mongo_release(state: State<'_, AppState>, id: String, cursor: u64) -> Result<()> {
    if let Some(Live::Mongo(m)) = state.sessions.read().await.get(&id) {
        m.release(cursor).await;
    }
    Ok(())
}

// ---- Redis -----------------------------------------------------------------

#[tauri::command]
async fn redis_databases(state: State<'_, AppState>, id: String) -> Result<Vec<redis_db::DbInfo>> {
    state.redis(&id).await?.databases().await
}

#[tauri::command]
async fn redis_scan(
    state: State<'_, AppState>,
    id: String,
    request: redis_db::ScanRequest,
) -> Result<redis_db::ScanPage> {
    state.redis(&id).await?.scan(request).await
}

#[tauri::command]
async fn redis_key_meta(
    state: State<'_, AppState>,
    id: String,
    db: i64,
    key: redis_cmd::RBytes,
) -> Result<redis_db::KeyMeta> {
    state.redis(&id).await?.key_meta(db, &key).await
}

#[tauri::command]
async fn redis_read(
    state: State<'_, AppState>,
    id: String,
    db: i64,
    key: redis_cmd::RBytes,
    request: redis_db::ReadRequest,
) -> Result<redis_db::ReadPage> {
    state.redis(&id).await?.read(db, &key, request).await
}

#[tauri::command]
async fn redis_edit(
    state: State<'_, AppState>,
    id: String,
    db: i64,
    key: redis_cmd::RBytes,
    edit: redis_db::Edit,
) -> Result<()> {
    state.redis(&id).await?.edit(db, &key, edit).await
}

#[tauri::command]
async fn redis_create_key(state: State<'_, AppState>, id: String, db: i64, key: redis_db::NewKey) -> Result<()> {
    state.redis(&id).await?.create(db, key).await
}

/// What the console would do with each line (refuse, ask), before running them.
#[tauri::command]
fn redis_check(lines: Vec<String>) -> Vec<redis_db::LineCheck> {
    redis_db::check_lines(&lines)
}

#[tauri::command]
async fn redis_run(
    state: State<'_, AppState>,
    id: String,
    db: i64,
    lines: Vec<String>,
    confirmed: bool,
) -> Result<redis_db::ConsoleRun> {
    Ok(state.redis(&id).await?.run_console(db, lines, confirmed).await)
}

#[tauri::command]
async fn export_table(state: State<'_, AppState>, id: String, request: db::transfer::ExportRequest) -> Result<u64> {
    state.check(&request.path, Access::Write)?;
    state.session(&id).await?.export_table(request).await
}

#[tauri::command]
async fn dump_schema(
    state: State<'_, AppState>,
    id: String,
    namespace: String,
    path: String,
    include_data: bool,
) -> Result<u64> {
    state.check(&path, Access::Write)?;
    state.session(&id).await?.dump_schema(&namespace, &path, include_data).await
}

#[tauri::command]
async fn preview_csv(
    state: State<'_, AppState>,
    path: String,
    delimiter: Option<String>,
) -> Result<db::transfer::CsvPreview> {
    state.check(&path, Access::Read)?;
    tokio::task::spawn_blocking(move || db::transfer::preview_csv(&path, delimiter))
        .await
        .map_err(|e| Error::msg(e.to_string()))?
}

#[tauri::command]
async fn import_csv(state: State<'_, AppState>, id: String, request: db::transfer::CsvImport) -> Result<u64> {
    state.check(&request.path, Access::Read)?;
    state.session(&id).await?.import_csv(request).await
}

/// Reads a text file the user picked (e.g. a .sql script to open in a console).
#[tauri::command]
async fn read_text_file(state: State<'_, AppState>, path: String) -> Result<String> {
    state.check(&path, Access::Read)?;
    const LIMIT: u64 = 50 * 1024 * 1024;
    if tokio::fs::metadata(&path).await?.len() > LIMIT {
        return Err(Error::msg("File is larger than 50 MB"));
    }
    let bytes = tokio::fs::read(&path).await?;
    String::from_utf8(bytes).map_err(|_| Error::msg("The file isn't UTF-8 text"))
}

/// Writes a file the user picked in a save dialog (exported query results).
#[tauri::command]
async fn save_text_file(state: State<'_, AppState>, path: String, contents: String) -> Result<()> {
    state.check(&path, Access::Write)?;
    tokio::fs::write(&path, contents).await?;
    Ok(())
}

/// Writes a result held by the interface as an Excel workbook (a file picked in a save dialog).
#[tauri::command]
async fn save_xlsx(
    state: State<'_, AppState>,
    path: String,
    columns: Vec<db::transfer::xlsx::ResultColumn>,
    rows: Vec<Vec<serde_json::Value>>,
) -> Result<()> {
    state.check(&path, Access::Write)?;
    tokio::task::spawn_blocking(move || db::transfer::xlsx::write_result(&path, columns, rows))
        .await
        .map_err(|e| Error::msg(e.to_string()))?
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileFilter {
    name: String,
    extensions: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PickFile {
    /// Save dialog (the file will be written) rather than open (read).
    save: bool,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    default_name: Option<String>,
    #[serde(default)]
    filters: Vec<FileFilter>,
}

/// Native open / save dialog. The chosen path is granted to the file commands.
#[tauri::command]
async fn pick_file(app: tauri::AppHandle, state: State<'_, AppState>, request: PickFile) -> Result<Option<String>> {
    use tauri_plugin_dialog::DialogExt;
    let mut dialog = app.dialog().file();
    if let Some(title) = &request.title {
        dialog = dialog.set_title(title);
    }
    if let Some(name) = &request.default_name {
        dialog = dialog.set_file_name(name);
    }
    for f in &request.filters {
        let extensions: Vec<&str> = f.extensions.iter().map(String::as_str).collect();
        dialog = dialog.add_filter(&f.name, &extensions);
    }
    let save = request.save;
    let picked =
        tokio::task::spawn_blocking(
            move || if save { dialog.blocking_save_file() } else { dialog.blocking_pick_file() },
        )
        .await
        .map_err(|e| Error::msg(e.to_string()))?;
    let Some(picked) = picked else { return Ok(None) };
    let path = picked.into_path().map_err(|e| Error::msg(e.to_string()))?;
    state.grant(path.clone(), if save { Access::Write } else { Access::Read });
    Ok(Some(path.to_string_lossy().into_owned()))
}

#[tauri::command]
async fn docker_discover() -> Result<Vec<docker::DockerCandidate>> {
    docker::discover().await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        .setup(|app| {
            #[cfg(desktop)]
            app.handle().plugin(tauri_plugin_updater::Builder::new().build())?;
            let dir = app.path().app_config_dir()?;
            let store = Store::load(dir.clone())?;
            app.manage(AppState {
                store: Mutex::new(store),
                sessions: RwLock::new(HashMap::new()),
                files: Default::default(),
                ui: ui_state::UiState::new(dir),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_connections,
            save_connection,
            delete_connection,
            list_folders,
            add_folder,
            rename_folder,
            delete_folder,
            move_connection,
            test_connection,
            connect,
            disconnect,
            tx_state,
            end_transaction,
            apply_console_changes,
            list_namespaces,
            list_tables,
            list_columns,
            execute,
            explain,
            cancel_query,
            data_compare,
            data_compare_progress,
            data_compare_cancel,
            data_compare_release,
            data_compare_script,
            data_compare_apply,
            data_compare_save,
            mongo_databases,
            mongo_collections,
            mongo_indexes,
            mongo_create_index,
            mongo_drop_index,
            mongo_find,
            mongo_count,
            mongo_insert,
            mongo_replace,
            mongo_delete,
            mongo_check,
            mongo_run,
            mongo_more,
            mongo_release,
            redis_databases,
            redis_scan,
            redis_key_meta,
            redis_read,
            redis_edit,
            redis_create_key,
            redis_check,
            redis_run,
            fetch_rows,
            release_rows,
            fetch_table,
            apply_changes,
            run_ddl,
            sqlite_rebuild,
            table_meta,
            table_ddl,
            schema_graph,
            schema_snapshot,
            export_table,
            dump_schema,
            preview_csv,
            import_csv,
            read_text_file,
            save_text_file,
            save_xlsx,
            pick_file,
            docker_discover,
            load_ui_state,
            save_ui_state,
        ])
        .run(tauri::generate_context!())
        .expect("error while running RustGrip");
}
