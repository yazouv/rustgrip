//! MongoDB sessions, next to the SQL ones of db.rs and the Redis ones of redis_db.rs: databases
//! and collections instead of schemas and tables, documents instead of rows, and a console that
//! reads mongosh-like lines (mongo_shell.rs) instead of SQL.
//!
//! A session holds two driver clients on the same settings: one for the sidebar and the
//! collection view, one for the console. The console's has an application name of its own, so
//! Stop finds its operations on the server (`currentOp`) and kills them (`killOp`).
//!
//! Documents cross to the frontend as Extended JSON text (mongo_shell::ejson) that reads back to
//! the same BSON. An edit replaces the document only if it is still the one that was read: the
//! filter is its `_id` and `$expr: {$eq: ["$$ROOT", <document as read>]}`.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bson::{Bson, Document, doc, oid::ObjectId};
use mongodb::options::{ClientOptions, ServerAddress, Socks5Proxy, Tls};
use mongodb::{Client, Cursor, Database};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, watch};

use crate::config::{ConnectionConfig, SslMode};
use crate::error::{Error, Result};
use crate::mongo_bridge::Bridge;
use crate::mongo_shell::{
    Call, Caution, Check, Refusal, Statement, check, ejson, ejson_doc, parse_document, parse_statement, parse_value,
    split_statements,
};
use crate::tunnel::Tunnel;

#[cfg(test)]
#[path = "mongo_live_tests.rs"]
mod mongo_live_tests;

/// Documents per page, in the collection view and in the console.
pub const PAGE: usize = 50;
/// Console cursors kept for "Load more" (the oldest are closed past this).
const MAX_CURSORS: usize = 32;
const SELECTION_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The collection view's reads; the console has no limit (it can be stopped).
const BROWSE_TIME: Duration = Duration::from_secs(60);

// ---- connection settings ----------------------------------------------------------------------

fn is_srv(uri: &str) -> bool {
    uri.trim_start().to_ascii_lowercase().starts_with("mongodb+srv://")
}

/// The URI's parts: (scheme with "://", user info, hosts, rest from the first '/' or '?').
fn split_uri(uri: &str) -> Option<(&str, Option<&str>, &str, &str)> {
    let uri = uri.trim();
    let at = uri.find("://")? + 3;
    let (scheme, after) = uri.split_at(at);
    let end = after.find(['/', '?']).unwrap_or(after.len());
    let (authority, rest) = after.split_at(end);
    Some(match authority.rfind('@') {
        Some(i) => (scheme, Some(&authority[..i]), &authority[i + 1..], rest),
        None => (scheme, None, authority, rest),
    })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The user and password of a URI (`mongodb://user:pw@host`), taken out of it: the password goes
/// to the keychain, the user to the settings' user field (unless one is set), and the URI is kept
/// without them. Returns the new URI, the user and the password.
pub fn take_credentials(uri: &str) -> (String, Option<String>, Option<String>) {
    let Some((scheme, Some(info), hosts, rest)) = split_uri(uri) else { return (uri.trim().to_owned(), None, None) };
    let (user, password) = match info.split_once(':') {
        Some((u, p)) => (u, Some(percent_decode(p))),
        None => (info, None),
    };
    let user = Some(percent_decode(user)).filter(|u| !u.is_empty());
    (format!("{scheme}{hosts}{rest}"), user, password)
}

/// Options of a URI the console can't honour: files are chosen in the TLS fields (the app only
/// reads files picked in a dialog), proxies are the app's own business.
fn check_uri(uri: &str) -> Result<()> {
    let query = uri.split_once('?').map(|(_, q)| q).unwrap_or("");
    for pair in query.split('&') {
        let key = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
        match key.as_str() {
            "tlscafile" | "tlscertificatekeyfile" | "tlscertificatekeyfilepassword" | "sslcafile" | "sslpemkeyfile" => {
                return Err(Error::msg("Set the CA file and the client certificate in the TLS fields, not in the URI"));
            }
            "proxyhost" | "proxyport" | "proxyusername" | "proxypassword" => {
                return Err(Error::msg("Proxy options of the URI aren't supported (use an SSH tunnel)"));
            }
            _ => {}
        }
    }
    Ok(())
}

/// The host and port an SSH tunnel forwards to: the first host of the URI, or the host and port
/// of the settings. An SRV URI lists no host of its own: it can't go through a tunnel.
pub fn tunnel_target(cfg: &ConnectionConfig) -> Result<(String, u16)> {
    let port = if cfg.port == 0 { cfg.kind.default_port() } else { cfg.port };
    let Some(uri) = cfg.uri.as_deref().map(str::trim).filter(|u| !u.is_empty()) else {
        return Ok((cfg.host.trim().to_owned(), port));
    };
    if is_srv(uri) {
        return Err(Error::msg(
            "A mongodb+srv:// URI can't go through an SSH tunnel: give one server's host and port instead",
        ));
    }
    let (_, _, hosts, _) = split_uri(uri).ok_or_else(|| Error::msg("Invalid MongoDB URI"))?;
    let first = hosts.split(',').next().unwrap_or("").trim();
    let (host, port) = match first.strip_prefix('[') {
        Some(v6) => {
            let (h, rest) = v6.split_once(']').unwrap_or((v6, ""));
            (h, rest.strip_prefix(':'))
        }
        None => match first.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (first, None),
        },
    };
    let port = match port {
        Some(p) => p.parse().map_err(|_| Error::msg(format!("Invalid port in the URI: {p}")))?,
        None => 27017,
    };
    Ok((host.to_owned(), port))
}

/// A driver error as mongosh writes it (`Unauthorized: not authorized on shop...`).
pub fn mongo_error(e: mongodb::error::Error) -> Error {
    use mongodb::error::{ErrorKind, WriteFailure};
    match e.kind.as_ref() {
        ErrorKind::Command(c) if !c.code_name.is_empty() => Error::msg(format!("{}: {}", c.code_name, c.message)),
        ErrorKind::Command(c) => Error::msg(c.message.clone()),
        ErrorKind::Write(WriteFailure::WriteError(w)) => match &w.code_name {
            Some(name) => Error::msg(format!("{name}: {}", w.message)),
            None => Error::msg(w.message.clone()),
        },
        ErrorKind::Write(WriteFailure::WriteConcernError(w)) => Error::msg(format!("{}: {}", w.code_name, w.message)),
        ErrorKind::Authentication { message, .. } => Error::msg(format!("Authentication failed: {message}")),
        ErrorKind::ServerSelection { message, .. } => Error::msg(selection_failure(message)),
        _ => Error::msg(e.to_string()),
    }
}

/// "Server selection timeout: No available servers. Topology: { ... Error: Kind: I/O error: ...,
/// labels: {} } ] }" says, at its core, why the server couldn't be reached.
fn selection_failure(message: &str) -> String {
    let core = message.split("Error: ").nth(1).map(|rest| {
        let rest = rest.strip_prefix("Kind: ").unwrap_or(rest);
        rest.split(", labels:").next().unwrap_or(rest).trim().trim_end_matches(['}', ']', ' ', ',']).to_owned()
    });
    match core.filter(|c| !c.is_empty()) {
        Some(c) => format!("Can't reach the MongoDB server: {c}"),
        None => format!("Can't reach the MongoDB server ({})", message.trim()),
    }
}

// ---- types crossing to the frontend ------------------------------------------------------------

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DbInfo {
    pub name: String,
    pub size_on_disk: u64,
    pub empty: bool,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CollInfo {
    pub name: String,
    /// collection, view or timeseries.
    pub kind: String,
    /// estimatedDocumentCount, for collections.
    pub count: Option<u64>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IndexInfo {
    pub name: String,
    /// The index specification (key, unique, expireAfterSeconds...) as Extended JSON.
    pub spec: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FindRequest {
    pub db: String,
    pub collection: String,
    /// Relaxed JSON; empty = everything / natural order / whole documents.
    #[serde(default)]
    pub filter: String,
    #[serde(default)]
    pub sort: String,
    #[serde(default)]
    pub projection: String,
    pub skip: u64,
    pub limit: u32,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FindPage {
    pub docs: Vec<String>,
    /// More documents follow this page.
    pub more: bool,
    pub elapsed_ms: f64,
}

#[derive(Serialize, Debug)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Reply {
    /// Documents of a cursor; `cursor` set when more can be fetched (`mongo_more`).
    Docs {
        docs: Vec<String>,
        cursor: Option<u64>,
    },
    /// One value as Extended JSON (a count, a result document, a command's reply...).
    Value {
        json: String,
    },
    Text {
        text: String,
    },
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleEntry {
    pub statement: String,
    /// The database it ran in.
    pub db: String,
    pub reply: Option<Reply>,
    pub refused: Option<Refusal>,
    pub unconfirmed: Option<Caution>,
    pub error: Option<String>,
    pub elapsed_ms: f64,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleRun {
    pub entries: Vec<ConsoleEntry>,
    /// The database after the run (`use` changes it).
    pub db: String,
    pub cancelled: bool,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct StatementCheck {
    pub statement: String,
    pub check: Option<Check>,
    pub error: Option<String>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct MoreDocs {
    pub docs: Vec<String>,
    pub more: bool,
}

/// What the console will do with each statement, before running them.
pub fn check_text(text: &str) -> Vec<StatementCheck> {
    split_statements(text)
        .into_iter()
        .map(|(s, e)| {
            let statement = text[s..e].to_owned();
            match parse_statement(&statement) {
                Ok(st) => StatementCheck { check: Some(check(&st)), statement, error: None },
                Err(err) => StatementCheck { error: Some(err.located(&statement)), statement, check: None },
            }
        })
        .collect()
}

fn invalid(text: &str, e: crate::mongo_shell::ParseError) -> Error {
    Error::msg(e.located(text))
}

/// Text of a document typed or edited by the user.
fn document(text: &str) -> Result<Document> {
    parse_document(text).map_err(|e| invalid(text, e))
}

/// Reads a whole cursor page: the documents and whether more follow.
async fn page(cursor: &mut Cursor<Document>, max: usize) -> Result<(Vec<String>, bool)> {
    let mut docs = Vec::new();
    while docs.len() < max && cursor.advance().await.map_err(mongo_error)? {
        let d = Document::try_from(cursor.current()).map_err(|e| Error::msg(e.to_string()))?;
        docs.push(ejson_doc(&d));
    }
    Ok((docs, cursor.has_next()))
}

/// The first write error of a write command's reply, as an error.
fn write_errors(reply: &Document) -> Result<()> {
    if let Ok(errors) = reply.get_array("writeErrors")
        && let Some(Bson::Document(first)) = errors.first()
    {
        let msg = first.get_str("errmsg").unwrap_or("write error");
        let name = first.get_str("codeName").ok();
        let more = if errors.len() > 1 { format!(" (and {} more)", errors.len() - 1) } else { String::new() };
        return Err(Error::msg(match name {
            Some(n) => format!("{n}: {msg}{more}"),
            None => format!("{msg}{more}"),
        }));
    }
    if let Ok(wc) = reply.get_document("writeConcernError") {
        return Err(Error::msg(format!("Write concern: {}", wc.get_str("errmsg").unwrap_or("error"))));
    }
    Ok(())
}

fn count_of(reply: &Document, key: &str) -> i64 {
    match reply.get(key) {
        Some(Bson::Int32(n)) => *n as i64,
        Some(Bson::Int64(n)) => *n,
        Some(Bson::Double(f)) => *f as i64,
        _ => 0,
    }
}

/// A count as mongosh shows it: a plain number.
fn int(n: i64) -> Bson {
    i32::try_from(n).map(Bson::Int32).unwrap_or(Bson::Int64(n))
}

/// `_id` first: a new ObjectId when the document has none.
fn with_id(d: Document) -> (Document, Bson) {
    if let Some(id) = d.get("_id") {
        return (d.clone(), id.clone());
    }
    let id = Bson::ObjectId(ObjectId::new());
    let mut out = doc! { "_id": id.clone() };
    out.extend(d);
    (out, id)
}

fn value(b: Bson) -> Reply {
    Reply::Value { json: ejson(&b) }
}

fn number(n: i64) -> Reply {
    Reply::Value { json: n.to_string() }
}

struct Cursors {
    open: HashMap<u64, Cursor<Document>>,
    order: VecDeque<u64>,
}

pub struct MongoSession {
    client: Client,
    console: Client,
    console_app: String,
    pub version: String,
    /// The database of the settings or of the URI: listed even when listDatabases is forbidden.
    default_db: Option<String>,
    /// Bumped by Stop: the console's running statement is dropped.
    cancel: watch::Sender<u64>,
    cursors: Mutex<Cursors>,
    next_cursor: AtomicU64,
    // Kept alive for as long as the session: dropping them closes the TLS bridge and the tunnel.
    bridge: Option<Bridge>,
    _tunnel: Option<Tunnel>,
}

impl MongoSession {
    pub async fn open(cfg: &ConnectionConfig, password: Option<&str>, tunnel: Option<Tunnel>) -> Result<Self> {
        let uri = cfg.uri.as_deref().map(str::trim).filter(|u| !u.is_empty());
        let mut opts = match uri {
            Some(u) => {
                check_uri(u)?;
                if tunnel.is_some() && is_srv(u) {
                    tunnel_target(cfg)?;
                }
                ClientOptions::parse(u).await.map_err(mongo_error)?
            }
            None => {
                let host = if cfg.host.trim().is_empty() { "127.0.0.1" } else { cfg.host.trim() };
                let port = if cfg.port == 0 { cfg.kind.default_port() } else { cfg.port };
                ClientOptions::builder()
                    .hosts(vec![ServerAddress::Tcp { host: host.to_owned(), port: Some(port) }])
                    .build()
            }
        };

        // TLS: the settings' mode; a URI asking for TLS (tls=true, or mongodb+srv) turns "off"
        // into "verify certificate + host name" (tlsInsecure / tlsAllowInvalidCertificates:
        // "required, not checked").
        let mut tls_cfg = cfg.clone();
        if let Some(Tls::Enabled(t)) = &opts.tls
            && matches!(cfg.ssl_mode, SslMode::Disable | SslMode::Prefer)
        {
            tls_cfg.ssl_mode =
                if t.allow_invalid_certificates == Some(true) { SslMode::Require } else { SslMode::VerifyFull };
        }
        let tls = crate::tls::client_config(&tls_cfg)?;
        opts.tls = Some(Tls::Disabled);

        // Credentials: the settings' user and auth database win over the URI's.
        let user = cfg.user.trim();
        let mut cred = opts.credential.take().unwrap_or_default();
        if !user.is_empty() {
            cred.username = Some(user.to_owned());
        }
        if let Some(p) = password.filter(|p| !p.is_empty()) {
            cred.password = Some(p.to_owned());
        }
        if let Some(src) = cfg.auth_source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cred.source = Some(src.to_owned());
        }
        if cred.username.is_some() || cred.mechanism.is_some() {
            opts.credential = Some(cred);
        }

        let default_db = cfg
            .database
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_owned)
            .or_else(|| opts.default_database.clone());

        // Through an SSH tunnel: one server, reached directly (replica set discovery would give
        // the members' own addresses, which the tunnel doesn't forward).
        if let Some(t) = &tunnel {
            let (host, port) = tunnel_target(cfg)?;
            opts.direct_connection = Some(true);
            opts.hosts = vec![match tls {
                // The bridge sends every connection into the tunnel; the host stays the server's
                // own, for its certificate.
                Some(_) => ServerAddress::Tcp { host, port: Some(port) },
                None => ServerAddress::Tcp { host: "127.0.0.1".into(), port: Some(t.local_port) },
            }];
        }
        let bridge = match tls {
            Some(tls) => Some(Bridge::start(tls, tunnel.as_ref().map(|t| t.local_port)).await?),
            None => None,
        };
        if let Some(b) = &bridge {
            let mut proxy = Socks5Proxy::builder().host("127.0.0.1").port(b.port).build();
            proxy.authentication = Some(b.credentials.clone());
            opts.socks5_proxy = Some(proxy);
        }
        opts.server_selection_timeout = Some(SELECTION_TIMEOUT);
        opts.connect_timeout = Some(CONNECT_TIMEOUT);
        opts.app_name = Some("RustGrip".into());

        let console_app = format!("RustGrip console {}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let mut console_opts = opts.clone();
        console_opts.app_name = Some(console_app.clone());
        let client = Client::with_options(opts).map_err(mongo_error)?;
        let console = Client::with_options(console_opts).map_err(mongo_error)?;

        let failed = |e: mongodb::error::Error, bridge: &Option<Bridge>| {
            // A refused TLS handshake reaches the driver as a refused proxy connection.
            match bridge.as_ref().and_then(Bridge::last_error) {
                Some(why) if matches!(e.kind.as_ref(), mongodb::error::ErrorKind::ServerSelection { .. }) => {
                    Error::msg(why)
                }
                _ => mongo_error(e),
            }
        };
        let admin = client.database("admin");
        let probe = admin.run_command(doc! { "buildInfo": 1 });
        let info = match &bridge {
            Some(b) => tokio::select! {
                r = probe => r,
                why = b.failure() => return Err(Error::msg(why)),
            },
            None => probe.await,
        };
        let info = info.map_err(|e| failed(e, &bridge))?;
        // buildInfo doesn't need a user: ping checks the credentials too.
        if let Err(e) = admin.run_command(doc! { "ping": 1 }).await {
            return Err(failed(e, &bridge));
        }
        let version = match info.get_str("version") {
            Ok(v) => format!("MongoDB {v}"),
            Err(_) => "MongoDB".into(),
        };
        let (cancel, _) = watch::channel(0);
        Ok(MongoSession {
            client,
            console,
            console_app,
            version,
            default_db,
            cancel,
            cursors: Mutex::new(Cursors { open: HashMap::new(), order: VecDeque::new() }),
            next_cursor: AtomicU64::new(1),
            bridge,
            _tunnel: tunnel,
        })
    }

    pub async fn close(&self) {
        self.cancel.send_modify(|g| *g += 1);
        self.cursors.lock().await.open.clear();
        self.client.clone().shutdown().immediate(true).await;
        self.console.clone().shutdown().immediate(true).await;
        let _ = &self.bridge;
    }

    // ---- browsing ---------------------------------------------------------------------------

    /// The databases, by name. A user without listDatabases sees those it has privileges on (or
    /// the database of the settings).
    pub async fn databases(&self) -> Result<Vec<DbInfo>> {
        match self.client.list_databases().authorized_databases(true).await {
            Ok(specs) => {
                let mut out: Vec<DbInfo> = specs
                    .into_iter()
                    .map(|s| DbInfo { name: s.name, size_on_disk: s.size_on_disk, empty: s.empty })
                    .collect();
                if let Some(d) = &self.default_db
                    && !out.iter().any(|x| &x.name == d)
                {
                    out.push(DbInfo { name: d.clone(), size_on_disk: 0, empty: true });
                }
                out.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(out)
            }
            Err(e) => match &self.default_db {
                Some(d) => Ok(vec![DbInfo { name: d.clone(), size_on_disk: 0, empty: false }]),
                None => Err(mongo_error(e)),
            },
        }
    }

    pub async fn collections(&self, db: &str) -> Result<Vec<CollInfo>> {
        use futures_util::TryStreamExt;
        use mongodb::results::CollectionType;
        let database = self.client.database(db);
        let specs: Vec<_> = database
            .list_collections()
            .authorized_collections(true)
            .await
            .map_err(mongo_error)?
            .try_collect()
            .await
            .map_err(mongo_error)?;
        let counts = futures_util::future::join_all(specs.iter().map(|s| {
            let coll = database.collection::<Document>(&s.name);
            let counted = matches!(s.collection_type, CollectionType::Collection | CollectionType::Timeseries);
            async move {
                if !counted {
                    return None;
                }
                coll.estimated_document_count().max_time(Duration::from_secs(5)).await.ok()
            }
        }))
        .await;
        let mut out: Vec<CollInfo> = specs
            .into_iter()
            .zip(counts)
            .map(|(s, count)| CollInfo {
                kind: match s.collection_type {
                    CollectionType::View => "view",
                    CollectionType::Timeseries => "timeseries",
                    _ => "collection",
                }
                .into(),
                name: s.name,
                count,
            })
            .collect();
        // system.* collections last.
        out.sort_by(|a, b| (a.name.starts_with("system."), &a.name).cmp(&(b.name.starts_with("system."), &b.name)));
        Ok(out)
    }

    pub async fn indexes(&self, db: &str, coll: &str) -> Result<Vec<IndexInfo>> {
        let database = self.client.database(db);
        let mut cursor = match database.run_cursor_command(doc! { "listIndexes": coll }).await {
            Ok(c) => c,
            // A view has no indexes.
            Err(e) if matches!(e.kind.as_ref(), mongodb::error::ErrorKind::Command(c) if c.code == 26 || c.code == 166) =>
            {
                return Ok(Vec::new());
            }
            Err(e) => return Err(mongo_error(e)),
        };
        let mut out = Vec::new();
        while cursor.advance().await.map_err(mongo_error)? {
            let d = Document::try_from(cursor.current()).map_err(|e| Error::msg(e.to_string()))?;
            out.push(IndexInfo { name: d.get_str("name").unwrap_or("").to_owned(), spec: ejson_doc(&d) });
        }
        Ok(out)
    }

    /// Creates an index; returns its name (given in the options, or made from the keys).
    pub async fn create_index(&self, db: &str, coll: &str, keys: &str, options: &str) -> Result<String> {
        let keys = document(keys)?;
        if keys.is_empty() {
            return Err(Error::msg("An index needs at least one key"));
        }
        let database = self.client.database(db);
        self.create_index_on(&database, coll, keys, document(options)?).await
    }

    pub async fn drop_index(&self, db: &str, coll: &str, name: &str) -> Result<()> {
        if name == "_id_" {
            return Err(Error::msg("The _id index can't be dropped"));
        }
        self.client.database(db).run_command(doc! { "dropIndexes": coll, "index": name }).await.map_err(mongo_error)?;
        Ok(())
    }

    /// One page of a collection: filter, sort and projection as typed, skip / limit.
    pub async fn find(&self, req: FindRequest) -> Result<FindPage> {
        let started = Instant::now();
        let filter = document(&req.filter)?;
        let sort = document(&req.sort)?;
        let projection = document(&req.projection)?;
        let limit = req.limit.clamp(1, 1000) as usize;
        let coll = self.client.database(&req.db).collection::<Document>(&req.collection);
        let mut find = coll.find(filter).skip(req.skip).limit(limit as i64 + 1).max_time(BROWSE_TIME);
        if !sort.is_empty() {
            find = find.sort(sort);
        }
        if !projection.is_empty() {
            find = find.projection(projection);
        }
        let mut cursor = find.await.map_err(mongo_error)?;
        let (docs, _) = page(&mut cursor, limit + 1).await?;
        let more = docs.len() > limit;
        let docs = docs.into_iter().take(limit).collect();
        Ok(FindPage { docs, more, elapsed_ms: started.elapsed().as_secs_f64() * 1000.0 })
    }

    /// countDocuments with the collection view's filter.
    pub async fn count(&self, db: &str, coll: &str, filter: &str) -> Result<u64> {
        let filter = document(filter)?;
        self.client
            .database(db)
            .collection::<Document>(coll)
            .count_documents(filter)
            .max_time(BROWSE_TIME)
            .await
            .map_err(mongo_error)
    }

    /// Inserts a document (typed as Extended JSON or shell syntax); returns its `_id`.
    pub async fn insert(&self, db: &str, coll: &str, text: &str) -> Result<String> {
        let (d, id) = with_id(document(text)?);
        let reply = self
            .client
            .database(db)
            .run_command(doc! { "insert": coll, "documents": [d] })
            .await
            .map_err(mongo_error)?;
        write_errors(&reply)?;
        Ok(ejson(&id))
    }

    /// Replaces the document `original` (the text it was read as) by `text`, only if it hasn't
    /// changed since it was read.
    pub async fn replace(&self, db: &str, coll: &str, original: &str, text: &str) -> Result<()> {
        let original = document(original)?;
        let mut new = document(text)?;
        let id = original.get("_id").cloned().ok_or_else(|| Error::msg("The document has no _id"))?;
        match new.get("_id") {
            None => {
                let mut with = doc! { "_id": id.clone() };
                with.extend(new);
                new = with;
            }
            Some(other) if *other != id => {
                return Err(Error::msg(
                    "The _id of a document can't change: insert a copy with the new _id and delete this one",
                ));
            }
            Some(_) => {}
        }
        let filter = doc! {
            "_id": id.clone(),
            "$expr": { "$eq": ["$$ROOT", { "$literal": original }] },
        };
        let coll = self.client.database(db).collection::<Document>(coll);
        let res = coll.replace_one(filter, new).await.map_err(mongo_error)?;
        if res.matched_count == 0 {
            let exists = coll.count_documents(doc! { "_id": id }).await.map_err(mongo_error)? > 0;
            return Err(Error::msg(if exists {
                "The document changed meanwhile: reload it and edit it again"
            } else {
                "The document no longer exists"
            }));
        }
        Ok(())
    }

    /// Deletes the document whose `_id` is `id` (Extended JSON).
    pub async fn delete(&self, db: &str, coll: &str, id: &str) -> Result<()> {
        let id = parse_value(id).map_err(|e| invalid(id, e))?;
        let res = self
            .client
            .database(db)
            .collection::<Document>(coll)
            .delete_one(doc! { "_id": id })
            .await
            .map_err(mongo_error)?;
        if res.deleted_count == 0 {
            return Err(Error::msg("The document no longer exists"));
        }
        Ok(())
    }

    // ---- console ----------------------------------------------------------------------------

    /// Stops the console's running statement: the statement is dropped, then its operations are
    /// killed on the server (found by the console client's application name). Dropped first: a
    /// killed operation's "interrupted" error, coming back before, would read as a plain error.
    pub async fn cancel(&self) {
        self.cancel.send_modify(|g| *g += 1);
        let admin = self.client.database("admin");
        let ops = admin
            .run_command(doc! { "currentOp": 1, "$ownOps": true, "appName": &self.console_app })
            .await
            .ok()
            .and_then(|r| r.get_array("inprog").ok().cloned())
            .unwrap_or_default();
        for op in ops {
            if let Some(opid) = op.as_document().and_then(|o| o.get("opid")) {
                let _ = admin.run_command(doc! { "killOp": 1, "op": opid.clone() }).await;
            }
        }
    }

    /// Runs the console text's statements one after the other in database `db` (a `use` moves
    /// the next ones). Refused statements and dangerous ones without `confirmed` aren't run; the
    /// run stops at the first error.
    pub async fn run_console(&self, db: String, text: String, confirmed: bool) -> ConsoleRun {
        let mut stop = self.cancel.subscribe();
        let mut db = db;
        let mut entries = Vec::new();
        let mut cancelled = false;
        for (s, e) in split_statements(&text) {
            let started = Instant::now();
            let statement = text[s..e].to_owned();
            let mut entry = ConsoleEntry {
                statement: statement.clone(),
                db: db.clone(),
                reply: None,
                refused: None,
                unconfirmed: None,
                error: None,
                elapsed_ms: 0.0,
            };
            let st = match parse_statement(&statement) {
                Ok(st) => st,
                Err(err) => {
                    entry.error = Some(err.located(&statement));
                    entries.push(entry);
                    break;
                }
            };
            match check(&st) {
                Check::Refuse { reason } => {
                    entry.refused = Some(reason);
                    entries.push(entry);
                    continue;
                }
                Check::Confirm { reason } if !confirmed => {
                    entry.unconfirmed = Some(reason);
                    entries.push(entry);
                    continue;
                }
                _ => {}
            }
            if stop.has_changed().unwrap_or(true) {
                cancelled = true;
                break;
            }
            // Stop first: a killed statement's "interrupted" error may be ready at the same time.
            let result = tokio::select! {
                biased;
                _ = stop.changed() => None,
                r = self.exec(&mut db, st) => Some(r),
            };
            entry.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            match result {
                None => {
                    cancelled = true;
                    entry.error = Some("Stopped: the operation was killed on the server".into());
                    entries.push(entry);
                    break;
                }
                Some(Ok(reply)) => entry.reply = Some(reply),
                Some(Err(err)) => {
                    entry.error = Some(err.to_string());
                    entries.push(entry);
                    break;
                }
            }
            entries.push(entry);
        }
        ConsoleRun { entries, db, cancelled }
    }

    /// The next page of a console cursor.
    pub async fn more(&self, id: u64) -> Result<MoreDocs> {
        let mut cursors = self.cursors.lock().await;
        let Some(mut cursor) = cursors.open.remove(&id) else {
            return Err(Error::msg("These results are no longer available: run the statement again"));
        };
        let mut stop = self.cancel.subscribe();
        let result = tokio::select! {
            biased;
            _ = stop.changed() => Err(Error::msg("Stopped: the operation was killed on the server")),
            r = page(&mut cursor, PAGE) => r,
        };
        let (docs, more) = result?;
        if more {
            cursors.open.insert(id, cursor);
        } else {
            cursors.order.retain(|x| *x != id);
        }
        Ok(MoreDocs { docs, more })
    }

    pub async fn release(&self, id: u64) {
        let mut cursors = self.cursors.lock().await;
        cursors.open.remove(&id);
        cursors.order.retain(|x| *x != id);
    }

    async fn keep(&self, cursor: Cursor<Document>) -> u64 {
        let id = self.next_cursor.fetch_add(1, Ordering::Relaxed);
        let mut cursors = self.cursors.lock().await;
        cursors.open.insert(id, cursor);
        cursors.order.push_back(id);
        while cursors.order.len() > MAX_CURSORS {
            if let Some(old) = cursors.order.pop_front() {
                cursors.open.remove(&old);
            }
        }
        id
    }

    /// A cursor command's first page; the cursor is kept when more documents follow.
    async fn cursor_reply(&self, database: &Database, cmd: Document) -> Result<Reply> {
        let mut cursor = database.run_cursor_command(cmd).await.map_err(mongo_error)?;
        let (docs, more) = page(&mut cursor, PAGE).await?;
        let cursor = if more { Some(self.keep(cursor).await) } else { None };
        Ok(Reply::Docs { docs, cursor })
    }

    async fn command(&self, database: &Database, cmd: Document) -> Result<Document> {
        database.run_command(cmd).await.map_err(mongo_error)
    }

    async fn exec(&self, db: &mut String, st: Statement) -> Result<Reply> {
        match st {
            Statement::ShowDbs => {
                let specs = self.console.list_databases().authorized_databases(true).await.map_err(mongo_error)?;
                let width = specs.iter().map(|s| s.name.chars().count()).max().unwrap_or(0);
                let text = specs
                    .iter()
                    .map(|s| format!("{:<width$}  {}", s.name, size_text(s.size_on_disk)))
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(Reply::Text { text })
            }
            Statement::ShowCollections => {
                let mut names = self.console.database(db).list_collection_names().await.map_err(mongo_error)?;
                names.sort();
                Ok(Reply::Text { text: names.join("\n") })
            }
            Statement::Use(name) => {
                if name.contains(['/', '\\', '.', ' ', '"', '$', '\0']) || name.len() > 63 {
                    return Err(Error::msg(format!("Invalid database name: {name}")));
                }
                *db = name;
                Ok(Reply::Text { text: format!("switched to db {db}") })
            }
            Statement::CurrentDb => Ok(Reply::Text { text: db.clone() }),
            Statement::Call(call) => match call.collection.clone() {
                None => self.db_call(db, call).await,
                Some(coll) => self.collection_call(db, &coll, call).await,
            },
        }
    }

    async fn db_call(&self, db: &str, c: Call) -> Result<Reply> {
        let database = self.console.database(db);
        let admin = self.console.database("admin");
        match c.method.as_str() {
            "runCommand" | "adminCommand" => {
                let cmd = match c.arg(0) {
                    Some(Bson::Document(d)) => d.clone(),
                    Some(Bson::String(name)) => doc! { name: 1 },
                    _ => return Err(Error::msg(format!("{}() takes a command document: {{ ping: 1 }}", c.method))),
                };
                let target = if c.method == "adminCommand" { &admin } else { &database };
                Ok(value(Bson::Document(self.command(target, cmd).await?)))
            }
            "dropDatabase" => Ok(value(Bson::Document(self.command(&database, doc! { "dropDatabase": 1 }).await?))),
            "getCollectionNames" => {
                let mut names = database.list_collection_names().await.map_err(mongo_error)?;
                names.sort();
                Ok(value(Bson::Array(names.into_iter().map(Bson::String).collect())))
            }
            "getCollectionInfos" => {
                let mut cmd = doc! { "listCollections": 1, "authorizedCollections": true };
                if let Some(Bson::Document(f)) = c.arg(0) {
                    cmd.insert("filter", f.clone());
                }
                self.cursor_reply(&database, cmd).await
            }
            "createCollection" => {
                let name = string_arg(&c, 0, "a collection name")?;
                let mut cmd = doc! { "create": name };
                if let Some(Bson::Document(o)) = c.arg(1) {
                    cmd.extend(o.clone());
                }
                Ok(value(Bson::Document(self.command(&database, cmd).await?)))
            }
            "createView" => {
                let name = string_arg(&c, 0, "a view name")?;
                let source = string_arg(&c, 1, "the source collection")?;
                let pipeline = match c.arg(2) {
                    Some(Bson::Array(p)) => p.clone(),
                    None => Vec::new(),
                    _ => return Err(Error::msg("createView() takes a pipeline: [ ... ]")),
                };
                let cmd = doc! { "create": name, "viewOn": source, "pipeline": pipeline };
                Ok(value(Bson::Document(self.command(&database, cmd).await?)))
            }
            "stats" => Ok(value(Bson::Document(self.command(&database, doc! { "dbStats": 1 }).await?))),
            "getName" => Ok(Reply::Text { text: db.to_owned() }),
            "version" => Ok(Reply::Text { text: self.version.trim_start_matches("MongoDB ").to_owned() }),
            "serverStatus" => Ok(value(Bson::Document(self.command(&admin, doc! { "serverStatus": 1 }).await?))),
            "hostInfo" => Ok(value(Bson::Document(self.command(&admin, doc! { "hostInfo": 1 }).await?))),
            "currentOp" => {
                let mut cmd = doc! { "currentOp": 1 };
                if let Some(Bson::Document(f)) = c.arg(0) {
                    cmd.extend(f.clone());
                }
                Ok(value(Bson::Document(self.command(&admin, cmd).await?)))
            }
            "killOp" => {
                let op = c.arg(0).cloned().ok_or_else(|| Error::msg("killOp() takes an operation id"))?;
                Ok(value(Bson::Document(self.command(&admin, doc! { "killOp": 1, "op": op }).await?)))
            }
            "getUsers" => Ok(value(Bson::Document(self.command(&database, doc! { "usersInfo": 1 }).await?))),
            "createUser" | "updateUser" => {
                let Some(Bson::Document(spec)) = c.arg(0) else {
                    return Err(Error::msg(format!(
                        "{}() takes a document: {{ user: ..., pwd: ..., roles: [...] }}",
                        c.method
                    )));
                };
                let mut spec = spec.clone();
                let name = match spec.remove("user") {
                    Some(Bson::String(u)) => u,
                    _ => return Err(Error::msg(format!("{}() needs a user name: {{ user: ... }}", c.method))),
                };
                let mut cmd = doc! { c.method.as_str(): name };
                cmd.extend(spec);
                Ok(value(Bson::Document(self.command(&database, cmd).await?)))
            }
            "dropUser" => {
                let name = string_arg(&c, 0, "a user name")?;
                Ok(value(Bson::Document(self.command(&database, doc! { "dropUser": name }).await?)))
            }
            "aggregate" => {
                let pipeline = pipeline_arg(&c)?;
                let mut cmd = doc! { "aggregate": 1, "pipeline": pipeline, "cursor": { "batchSize": PAGE as i32 } };
                if let Some(Bson::Document(o)) = c.arg(1) {
                    cmd.extend(o.clone());
                }
                self.cursor_reply(&database, cmd).await
            }
            m => Err(Error::msg(format!("db.{m}() isn't supported in the console"))),
        }
    }

    async fn collection_call(&self, db: &str, coll: &str, c: Call) -> Result<Reply> {
        let database = self.console.database(db);
        let collection = database.collection::<Document>(coll);
        let filter = |i: usize| -> Result<Document> {
            match c.arg(i) {
                None | Some(Bson::Null) => Ok(Document::new()),
                Some(Bson::Document(d)) => Ok(d.clone()),
                Some(Bson::ObjectId(id)) => Ok(doc! { "_id": *id }),
                _ => Err(Error::msg(format!("{}() takes a filter document as argument {}", c.method, i + 1))),
            }
        };
        let options = |i: usize| -> Result<Document> {
            match c.arg(i) {
                None | Some(Bson::Null) => Ok(Document::new()),
                Some(Bson::Document(d)) => Ok(d.clone()),
                _ => Err(Error::msg(format!("{}() takes an options document as argument {}", c.method, i + 1))),
            }
        };
        match c.method.as_str() {
            "find" => {
                let mut cmd = doc! { "find": coll, "filter": filter(0)? };
                if let Some(Bson::Document(p)) = c.arg(1) {
                    cmd.insert("projection", p.clone());
                }
                let mut batch = false;
                let mut count = false;
                let mut explain: Option<Bson> = None;
                for (name, args) in &c.chain {
                    let arg = args.first().cloned();
                    match name.as_str() {
                        "sort" | "projection" | "hint" | "collation" | "comment" | "maxTimeMS" | "skip" | "limit"
                        | "batchSize" => {
                            let Some(arg) = arg else {
                                return Err(Error::msg(format!(".{name}() needs an argument")));
                            };
                            if name == "batchSize" {
                                batch = true;
                            }
                            cmd.insert(name.as_str(), arg);
                        }
                        "count" => count = true,
                        "explain" => explain = Some(arg.unwrap_or_else(|| Bson::String("queryPlanner".into()))),
                        _ => {}
                    }
                }
                if count {
                    let mut agg =
                        doc! { "count": coll, "query": cmd.get_document("filter").cloned().unwrap_or_default() };
                    for k in ["skip", "limit", "hint", "collation"] {
                        if let Some(v) = cmd.get(k) {
                            agg.insert(k, v.clone());
                        }
                    }
                    let reply = self.command(&database, agg).await?;
                    return Ok(number(count_of(&reply, "n")));
                }
                if let Some(verbosity) = explain {
                    let reply = self.command(&database, doc! { "explain": cmd, "verbosity": verbosity }).await?;
                    return Ok(value(Bson::Document(reply)));
                }
                if !batch {
                    cmd.insert("batchSize", PAGE as i32);
                }
                self.cursor_reply(&database, cmd).await
            }
            "findOne" => {
                let mut cmd = doc! { "find": coll, "filter": filter(0)?, "limit": 1, "singleBatch": true };
                if let Some(Bson::Document(p)) = c.arg(1) {
                    cmd.insert("projection", p.clone());
                }
                let mut cursor = database.run_cursor_command(cmd).await.map_err(mongo_error)?;
                let (docs, _) = page(&mut cursor, 1).await?;
                Ok(Reply::Value { json: docs.into_iter().next().unwrap_or_else(|| "null".into()) })
            }
            "aggregate" => {
                let pipeline = pipeline_arg(&c)?;
                let mut cmd = doc! { "aggregate": coll, "pipeline": pipeline, "cursor": { "batchSize": PAGE as i32 } };
                let opts = options(1)?;
                for (k, v) in opts {
                    if k == "batchSize" {
                        cmd.insert("cursor", doc! { "batchSize": v });
                    } else {
                        cmd.insert(k, v);
                    }
                }
                self.cursor_reply(&database, cmd).await
            }
            "countDocuments" | "count" => {
                let opts = options(1)?;
                let mut pipeline = vec![Bson::Document(doc! { "$match": filter(0)? })];
                if let Some(skip) = opts.get("skip") {
                    pipeline.push(Bson::Document(doc! { "$skip": skip.clone() }));
                }
                if let Some(limit) = opts.get("limit") {
                    pipeline.push(Bson::Document(doc! { "$limit": limit.clone() }));
                }
                pipeline.push(Bson::Document(doc! { "$group": { "_id": 1, "n": { "$sum": 1 } } }));
                let mut cmd = doc! { "aggregate": coll, "pipeline": pipeline, "cursor": {} };
                for k in ["hint", "collation", "maxTimeMS"] {
                    if let Some(v) = opts.get(k) {
                        cmd.insert(k, v.clone());
                    }
                }
                let mut cursor = database.run_cursor_command(cmd).await.map_err(mongo_error)?;
                let n = if cursor.advance().await.map_err(mongo_error)? {
                    let d = Document::try_from(cursor.current()).map_err(|e| Error::msg(e.to_string()))?;
                    count_of(&d, "n")
                } else {
                    0
                };
                Ok(number(n))
            }
            "estimatedDocumentCount" => {
                let n = collection.estimated_document_count().await.map_err(mongo_error)?;
                Ok(number(n as i64))
            }
            "distinct" => {
                let key = string_arg(&c, 0, "a field name")?;
                let reply = self.command(&database, doc! { "distinct": coll, "key": key, "query": filter(1)? }).await?;
                Ok(value(reply.get("values").cloned().unwrap_or(Bson::Array(Vec::new()))))
            }
            "insertOne" => {
                let Some(Bson::Document(d)) = c.arg(0) else {
                    return Err(Error::msg("insertOne() takes a document"));
                };
                let (d, id) = with_id(d.clone());
                let mut cmd = doc! { "insert": coll, "documents": [d] };
                cmd.extend(options(1)?);
                let reply = self.command(&database, cmd).await?;
                write_errors(&reply)?;
                Ok(value(Bson::Document(doc! { "acknowledged": true, "insertedId": id })))
            }
            "insertMany" => {
                let Some(Bson::Array(items)) = c.arg(0) else {
                    return Err(Error::msg("insertMany() takes an array of documents"));
                };
                let mut docs = Vec::new();
                let mut ids = Document::new();
                for (i, item) in items.iter().enumerate() {
                    let Bson::Document(d) = item else {
                        return Err(Error::msg("insertMany() takes an array of documents"));
                    };
                    let (d, id) = with_id(d.clone());
                    docs.push(d);
                    ids.insert(i.to_string(), id);
                }
                let mut cmd = doc! { "insert": coll, "documents": docs };
                cmd.extend(options(1)?);
                let reply = self.command(&database, cmd).await?;
                write_errors(&reply)?;
                Ok(value(Bson::Document(doc! { "acknowledged": true, "insertedIds": ids })))
            }
            "updateOne" | "updateMany" | "replaceOne" => {
                let update = match (c.method.as_str(), c.arg(1)) {
                    ("replaceOne", Some(Bson::Document(d))) => Bson::Document(d.clone()),
                    ("replaceOne", _) => return Err(Error::msg("replaceOne() takes a filter and a document")),
                    (_, Some(u @ (Bson::Document(_) | Bson::Array(_)))) => u.clone(),
                    _ => {
                        return Err(Error::msg(format!(
                            "{}() takes a filter and an update: {{ $set: {{ ... }} }} or a pipeline",
                            c.method
                        )));
                    }
                };
                let mut statement = doc! { "q": filter(0)?, "u": update, "multi": c.method == "updateMany" };
                let mut opts = options(2)?;
                let wc = opts.remove("writeConcern");
                statement.extend(opts);
                let mut cmd = doc! { "update": coll, "updates": [statement] };
                if let Some(wc) = wc {
                    cmd.insert("writeConcern", wc);
                }
                let reply = self.command(&database, cmd).await?;
                write_errors(&reply)?;
                let upserted = reply.get_array("upserted").ok().and_then(|u| u.first()).and_then(|u| u.as_document());
                let upserted_id = upserted.and_then(|u| u.get("_id")).cloned().unwrap_or(Bson::Null);
                let upserts = i64::from(upserted.is_some());
                Ok(value(Bson::Document(doc! {
                    "acknowledged": true,
                    "insertedId": upserted_id,
                    "matchedCount": int(count_of(&reply, "n") - upserts),
                    "modifiedCount": int(count_of(&reply, "nModified")),
                    "upsertedCount": int(upserts),
                })))
            }
            "deleteOne" | "deleteMany" => {
                let mut statement = doc! { "q": filter(0)?, "limit": if c.method == "deleteOne" { 1 } else { 0 } };
                let mut opts = options(1)?;
                let wc = opts.remove("writeConcern");
                statement.extend(opts);
                let mut cmd = doc! { "delete": coll, "deletes": [statement] };
                if let Some(wc) = wc {
                    cmd.insert("writeConcern", wc);
                }
                let reply = self.command(&database, cmd).await?;
                write_errors(&reply)?;
                Ok(value(Bson::Document(doc! { "acknowledged": true, "deletedCount": int(count_of(&reply, "n")) })))
            }
            "findOneAndUpdate" | "findOneAndReplace" | "findOneAndDelete" => {
                let mut cmd = doc! { "findAndModify": coll, "query": filter(0)? };
                let opts_at = if c.method == "findOneAndDelete" {
                    cmd.insert("remove", true);
                    1
                } else {
                    match c.arg(1) {
                        Some(u @ (Bson::Document(_) | Bson::Array(_))) => cmd.insert("update", u.clone()),
                        _ => return Err(Error::msg(format!("{}() takes a filter and an update", c.method))),
                    };
                    2
                };
                for (k, v) in options(opts_at)? {
                    match k.as_str() {
                        "returnDocument" => {
                            cmd.insert("new", v.as_str() == Some("after"));
                        }
                        "returnNewDocument" => {
                            cmd.insert("new", v);
                        }
                        "projection" => {
                            cmd.insert("fields", v);
                        }
                        _ => {
                            cmd.insert(k, v);
                        }
                    }
                }
                let reply = self.command(&database, cmd).await?;
                Ok(value(reply.get("value").cloned().unwrap_or(Bson::Null)))
            }
            "createIndex" | "createIndexes" => {
                let keys: Vec<Document> = match (c.method.as_str(), c.arg(0)) {
                    ("createIndex", Some(Bson::Document(k))) => vec![k.clone()],
                    ("createIndexes", Some(Bson::Array(a))) => {
                        a.iter().filter_map(|k| k.as_document().cloned()).collect()
                    }
                    _ => return Err(Error::msg(format!("{}() takes the index keys: {{ field: 1 }}", c.method))),
                };
                let opts = options(1)?;
                let mut names = Vec::new();
                for k in keys {
                    let name = self.create_index_on(&database, coll, k, opts.clone()).await?;
                    names.push(Bson::String(name));
                }
                Ok(match names.len() {
                    1 => Reply::Text { text: names[0].as_str().unwrap_or_default().to_owned() },
                    _ => value(Bson::Array(names)),
                })
            }
            "dropIndex" => {
                let index =
                    c.arg(0).cloned().ok_or_else(|| Error::msg("dropIndex() takes an index name or its keys"))?;
                Ok(value(Bson::Document(self.command(&database, doc! { "dropIndexes": coll, "index": index }).await?)))
            }
            "dropIndexes" => {
                let index = c.arg(0).cloned().unwrap_or(Bson::String("*".into()));
                Ok(value(Bson::Document(self.command(&database, doc! { "dropIndexes": coll, "index": index }).await?)))
            }
            "getIndexes" => {
                let mut cursor =
                    database.run_cursor_command(doc! { "listIndexes": coll }).await.map_err(mongo_error)?;
                let (docs, _) = page(&mut cursor, 10_000).await?;
                Ok(Reply::Docs { docs, cursor: None })
            }
            "drop" => match database.run_command(doc! { "drop": coll }).await {
                Ok(_) => Ok(value(Bson::Boolean(true))),
                Err(e) if matches!(e.kind.as_ref(), mongodb::error::ErrorKind::Command(c) if c.code == 26) => {
                    Ok(value(Bson::Boolean(false)))
                }
                Err(e) => Err(mongo_error(e)),
            },
            "stats" => {
                let cmd = doc! {
                    "aggregate": coll,
                    "pipeline": [{ "$collStats": { "storageStats": {}, "count": {} } }],
                    "cursor": {},
                };
                let mut cursor = database.run_cursor_command(cmd).await.map_err(mongo_error)?;
                let (docs, _) = page(&mut cursor, 1).await?;
                Ok(Reply::Value { json: docs.into_iter().next().unwrap_or_else(|| "null".into()) })
            }
            "renameCollection" => {
                let to = string_arg(&c, 0, "the new name")?;
                let drop_target = matches!(c.arg(1), Some(Bson::Boolean(true)));
                let cmd = doc! { "renameCollection": format!("{db}.{coll}"), "to": format!("{db}.{to}"), "dropTarget": drop_target };
                Ok(value(Bson::Document(self.command(&self.console.database("admin"), cmd).await?)))
            }
            m => Err(Error::msg(format!("{m}() isn't supported in the console"))),
        }
    }

    async fn create_index_on(
        &self,
        database: &Database,
        coll: &str,
        keys: Document,
        mut spec: Document,
    ) -> Result<String> {
        let name = match spec.get_str("name") {
            Ok(n) => n.to_owned(),
            Err(_) => keys
                .iter()
                .map(|(k, v)| match v {
                    Bson::String(s) => format!("{k}_{s}"),
                    other => format!("{k}_{}", ejson(other)),
                })
                .collect::<Vec<_>>()
                .join("_"),
        };
        spec.insert("key", keys);
        spec.insert("name", name.clone());
        let reply = self.command(database, doc! { "createIndexes": coll, "indexes": [spec] }).await?;
        write_errors(&reply)?;
        Ok(name)
    }
}

fn string_arg(c: &Call, i: usize, what: &str) -> Result<String> {
    match c.arg(i) {
        Some(Bson::String(s)) => Ok(s.clone()),
        _ => Err(Error::msg(format!("{}() takes {what} (a string) as argument {}", c.method, i + 1))),
    }
}

fn pipeline_arg(c: &Call) -> Result<Vec<Bson>> {
    match c.arg(0) {
        Some(Bson::Array(p)) => Ok(p.clone()),
        None => Ok(Vec::new()),
        Some(Bson::Document(stage)) => Ok(vec![Bson::Document(stage.clone())]),
        _ => Err(Error::msg("aggregate() takes a pipeline: [ { $match: ... }, ... ]")),
    }
}

/// "40.00 KiB", like mongosh's show dbs.
fn size_text(bytes: u64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    format!("{v:.2} {}", units[u])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_credentials_move_out() {
        assert_eq!(
            take_credentials("mongodb://ada:p%40ss@db1:27017,db2/shop?authSource=admin"),
            ("mongodb://db1:27017,db2/shop?authSource=admin".into(), Some("ada".into()), Some("p@ss".into()))
        );
        assert_eq!(
            take_credentials("mongodb+srv://ada@cluster0.example.net/"),
            ("mongodb+srv://cluster0.example.net/".into(), Some("ada".into()), None)
        );
        assert_eq!(take_credentials("mongodb://h"), ("mongodb://h".into(), None, None));
        // An @ in the password must be encoded; the last @ ends the user info.
        assert_eq!(take_credentials("mongodb://u:a@b@h").2.as_deref(), Some("a@b"));
    }

    #[test]
    fn tunnel_targets() {
        let mut cfg: ConnectionConfig =
            serde_json::from_str(r#"{"name":"m","kind":"mongo","host":"db","port":27018}"#).unwrap();
        assert_eq!(tunnel_target(&cfg).unwrap(), ("db".into(), 27018));
        cfg.uri = Some("mongodb://a.example:27100,b.example/x".into());
        assert_eq!(tunnel_target(&cfg).unwrap(), ("a.example".into(), 27100));
        cfg.uri = Some("mongodb://[::1]:27019".into());
        assert_eq!(tunnel_target(&cfg).unwrap(), ("::1".into(), 27019));
        cfg.uri = Some("mongodb://solo".into());
        assert_eq!(tunnel_target(&cfg).unwrap(), ("solo".into(), 27017));
        cfg.uri = Some("mongodb+srv://cluster0.example.net".into());
        assert!(tunnel_target(&cfg).is_err());
    }

    #[test]
    fn uri_file_options_are_refused() {
        assert!(check_uri("mongodb://h/?tls=true&tlsCAFile=/etc/ca.pem").is_err());
        assert!(check_uri("mongodb://h/?proxyHost=x").is_err());
        assert!(check_uri("mongodb://h/?tls=true&replicaSet=rs0").is_ok());
    }

    #[test]
    fn server_selection_errors_are_shortened() {
        let m = "Server selection timeout: No available servers. Topology: { Type: Unknown, Servers: [ { Address: 127.0.0.1:1, Type: Unknown, Error: Kind: I/O error: Connection refused (os error 10061), labels: {} } ] }";
        assert_eq!(
            selection_failure(m),
            "Can't reach the MongoDB server: I/O error: Connection refused (os error 10061)"
        );
    }

    #[test]
    fn statements_are_checked_before_running() {
        let checks = check_text("db.a.find()\ndb.a.drop()\ndb.a.frob()");
        assert_eq!(checks.len(), 3);
        assert_eq!(checks[0].check, Some(Check::Run));
        assert_eq!(checks[1].check, Some(Check::Confirm { reason: Caution::Drop }));
        assert!(checks[2].error.as_deref().unwrap().contains("frob"));
    }
}
