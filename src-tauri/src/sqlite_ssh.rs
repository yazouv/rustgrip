//! SQLite over SSH: a database file on a server, used through the server's own `sqlite3`
//! command-line shell, run over an SSH exec channel. The file is never copied.
//!
//! The protocol (how statements are framed, how values are read back exactly) is in
//! `sqlite_cli.rs`. Here: the processes and the session.
//!
//! - Two SSH connections: one for the console's `sqlite3` (a paused result leaves that process
//!   blocked on its output, which stalls the whole SSH connection it runs on), one for the
//!   app's own `sqlite3` (schema tree, data editor, edits, exports...) and for Stop. Each is
//!   opened when first needed and again after it drops.
//! - The console process keeps the session state (ATTACH, PRAGMA, temp tables,
//!   transactions) as a local console connection does. Statements run one at a time; their
//!   rows are streamed into the console's paging (`paging::drive`), so a result past the row
//!   cap pauses with the remote process waiting, as a local stream would.
//! - Before a query (SELECT / WITH / VALUES) the console sends, in the same write, a probe:
//!   `CREATE TEMP VIEW` over the query and `pragma_table_info` of that view (the query isn't
//!   run by that), then `DROP VIEW`. It gives the column names and declared types even when
//!   the query returns no row (the shell prints no header then). The probe goes in the temp
//!   schema, which is writable even on a read-only file; if the query can't be a view (it uses
//!   parameters...), the names come from the header line and the types from the values.
//! - Where result columns come from (to edit a console result in place): the main schema's
//!   SQL is replayed in a local in-memory SQLite (the "shadow", refreshed when the remote
//!   `schema_version` changes, read in the same probe), the query is prepared there and
//!   `sqlite3_column_table_name` / `origin_name` say which table column each result column is.
//! - Stop: the shell has no way to interrupt a statement other than SIGINT, after which it
//!   exits (it quits reading a script once interrupted). So Stop sends `kill -INT <pid>` over
//!   the other SSH connection: the statement stops, SQLite rolls back what was not committed
//!   (an open transaction is rolled back) and the process ends; the next query starts a new one,
//!   without the temp tables, ATTACHes and PRAGMA settings of the old one. The error says so.
//! - A dropped connection (keepalives every 30 s, or a failed write) ends the processes on it:
//!   the command that saw it fails with a clear message, and the next one reconnects.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use russh::ChannelMsg;
use russh::client::Msg;
use serde_json::Value;
use tokio::sync::{Mutex, MutexGuard, oneshot};

use super::paging::{self, Item, Source};
use super::result_source::Origin;
use super::sqlite_cli::{self as cli, CliValue, FileState, Framing, RecordScanner};
use super::{ColumnMeta, ScriptResult, StatementResult};
use crate::config::{ConnectionConfig, Secrets, SshConfig};
use crate::error::{Error, Result};
use crate::tunnel::{self, HostKeys, SshSession};

/// SSH connection and launcher handshake, each.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// The JSON of a value, built as `sqlite_cell` builds it for local SQLite.
pub fn to_json(v: CliValue) -> Value {
    match v {
        CliValue::Null => Value::Null,
        CliValue::Int(n) => super::int(n as i128),
        CliValue::Real(r) => super::float(r),
        CliValue::Text(s) => Value::String(s),
        CliValue::Blob(b) => super::blob(b),
    }
}

fn name_of(v: &CliValue) -> String {
    v.text().unwrap_or_default()
}

/// Whether writes can work, and why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    ReadWrite,
    /// The file isn't writable by the SSH user.
    FileReadOnly,
    /// The file is, but its folder isn't: SQLite can't create its journal (or WAL) files there.
    DirReadOnly,
}

/// Where and how to reach the database.
struct Target {
    ssh: SshConfig,
    secrets: Secrets,
    /// Host keys seen at the first connection: later connections must show the same.
    known: std::sync::Mutex<HostKeys>,
    path: String,
    dir: String,
    name: String,
    binary: String,
}

impl Target {
    fn from(cfg: &ConnectionConfig, secrets: &Secrets, known: HostKeys) -> Result<Self> {
        let ssh = cfg.ssh.clone().ok_or_else(|| Error::msg("SQLite over SSH needs the SSH server's settings"))?;
        let (path, dir, name) = cli::remote_path(cfg.file_path.as_deref().unwrap_or_default()).map_err(Error::msg)?;
        let binary = cfg
            .sqlite_ssh
            .as_ref()
            .and_then(|s| s.binary.as_deref())
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .unwrap_or("sqlite3")
            .to_owned();
        if binary.contains(['\n', '\r', '\0']) {
            return Err(Error::msg("The path of sqlite3 can't contain line breaks"));
        }
        Ok(Target { ssh, secrets: secrets.clone(), known: std::sync::Mutex::new(known), path, dir, name, binary })
    }

    fn who(&self) -> String {
        format!("{}@{}", self.ssh.user, self.ssh.host)
    }

    async fn connect(&self) -> Result<(SshSession, HostKeys)> {
        let known = self.known.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (session, seen) =
            tokio::time::timeout(CONNECT_TIMEOUT, tunnel::connect(&self.ssh, &self.secrets, known.clone()))
                .await
                .map_err(|_| {
                    Error::msg(format!(
                        "No answer from the SSH server {}:{} within {} s",
                        self.ssh.host,
                        self.ssh.port,
                        CONNECT_TIMEOUT.as_secs()
                    ))
                })??;
        let mut pinned = self.known.lock().unwrap_or_else(|e| e.into_inner());
        pinned.server = pinned.server.take().or(seen.server.clone());
        pinned.jump = pinned.jump.take().or(seen.jump.clone());
        Ok((session, seen))
    }
}

/// What the launcher reported before starting sqlite3.
struct Launch {
    version: (u32, u32, u32),
    /// The folder of the file, as an absolute path.
    dir: String,
    state: FileState,
}

/// One event of an exchange (one statement and its sentinels).
enum Ev {
    /// A header or row line.
    Record(Vec<u8>),
    /// The statement succeeded (rows changed by it).
    Changes(u64),
    /// Both sentinels came: the statement's error, if any.
    End(Option<String>),
}

/// The whole output of a statement.
#[derive(Default, Debug)]
pub(crate) struct Collected {
    pub names: Vec<String>,
    pub rows: Vec<Vec<CliValue>>,
    pub affected: u64,
}

/// A running `sqlite3` (or its launcher, before `go`).
pub(crate) struct Proc {
    ch: russh::Channel<Msg>,
    /// The SSH connection it runs on.
    conn: Arc<SshSession>,
    pid: u32,
    token: String,
    seq: u64,
    out: Vec<u8>,
    /// Start of what wasn't read yet in `out`.
    pos: usize,
    scan: RecordScanner,
    err: Vec<u8>,
    /// `total_changes` after the last statement.
    total: i64,
    /// Exchanges sent and not read to their end yet: with any, the stream isn't at a known place.
    pending: usize,
    /// Why it ended, once it did.
    gone: Option<String>,
    /// The session's Stop count when it started: a process that ends after a Stop was stopped.
    cancels: u64,
}

impl Proc {
    fn busy(&self) -> bool {
        self.pending > 0
    }

    async fn fill(&mut self) -> std::result::Result<(), String> {
        loop {
            if let Some(why) = &self.gone {
                return Err(why.clone());
            }
            match self.ch.wait().await {
                Some(ChannelMsg::Data { data }) => {
                    self.out.extend_from_slice(&data);
                    return Ok(());
                }
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                    self.err.extend_from_slice(&data);
                    return Ok(());
                }
                Some(ChannelMsg::Eof | ChannelMsg::Close) | None => {
                    let stderr = String::from_utf8_lossy(&self.err);
                    let last = stderr.lines().map(str::trim).rfind(|l| !l.is_empty() && !l.contains("rg_"));
                    self.gone = Some(match last {
                        Some(l) => format!("the sqlite3 process on the server ended ({l})"),
                        None => "the SSH connection or the sqlite3 process on the server was lost".to_owned(),
                    });
                }
                Some(_) => {}
            }
        }
    }

    async fn write(&mut self, s: &str) -> std::result::Result<(), String> {
        if let Some(why) = &self.gone {
            return Err(why.clone());
        }
        self.ch.data(s.as_bytes()).await.map_err(|e| {
            let why = format!("the SSH connection was lost ({e})");
            self.gone = Some(why.clone());
            why
        })
    }

    /// A launcher line (plain text: no quoting rules).
    async fn plain_line(&mut self) -> std::result::Result<String, String> {
        loop {
            if let Some(n) = self.out[self.pos..].iter().position(|&c| c == b'\n') {
                let line = String::from_utf8_lossy(&self.out[self.pos..self.pos + n]).trim_end().to_owned();
                self.pos += n + 1;
                return Ok(line);
            }
            self.fill().await?;
        }
    }

    /// The next record of sqlite3's output (a line break inside quotes doesn't end it).
    async fn record(&mut self) -> std::result::Result<Vec<u8>, String> {
        loop {
            if let Some(n) = self.scan.find(&self.out[self.pos..]) {
                let rec = self.out[self.pos..self.pos + n].to_vec();
                self.pos += n + 1;
                self.scan.reset();
                if self.pos > 64 * 1024 && self.pos * 2 > self.out.len() {
                    self.out.drain(..self.pos);
                    self.pos = 0;
                }
                return Ok(rec);
            }
            self.fill().await?;
        }
    }

    /// stderr up to the line holding `mark` (that line is dropped).
    async fn stderr_until(&mut self, mark: &str) -> std::result::Result<String, String> {
        loop {
            if let Some(i) = find(&self.err, mark.as_bytes())
                && let Some(nl) = self.err[i..].iter().position(|&c| c == b'\n')
            {
                let start = self.err[..i].iter().rposition(|&c| c == b'\n').map_or(0, |p| p + 1);
                let block = String::from_utf8_lossy(&self.err[..start]).into_owned();
                self.err.drain(..i + nl + 1);
                return Ok(block);
            }
            self.fill().await?;
        }
    }

    /// Sends statements (already `cli::prepare`d), each with its sentinels, in one write.
    async fn send(&mut self, statements: &[&str]) -> std::result::Result<Vec<Framing>, String> {
        let mut text = String::new();
        let mut frames = Vec::new();
        for s in statements {
            self.seq += 1;
            let f = Framing::new(&self.token, self.seq);
            text.push_str(&f.wrap(s));
            frames.push(f);
        }
        self.pending += frames.len();
        self.write(&text).await?;
        Ok(frames)
    }

    async fn next(&mut self, f: &Framing) -> std::result::Result<Ev, String> {
        let rec = self.record().await?;
        if rec == f.mark.as_bytes() {
            let err = self.stderr_until(&f.mark).await?;
            self.pending = self.pending.saturating_sub(1);
            return Ok(Ev::End(if err.trim().is_empty() { None } else { Some(cli::clean_error(&err)) }));
        }
        if let Some((changes, total)) = cli::parse_changes(&rec) {
            // sqlite3_changes() keeps the count of the last INSERT / UPDATE / DELETE: it is this
            // statement's only if the total moved.
            let affected = if total > self.total { changes.max(0) as u64 } else { 0 };
            self.total = total;
            return Ok(Ev::Changes(affected));
        }
        Ok(Ev::Record(rec))
    }

    /// Reads a whole exchange. Err: the statement's error (or the process's end).
    async fn collect(&mut self, f: &Framing) -> std::result::Result<Collected, String> {
        let mut c = Collected::default();
        let mut header = false;
        loop {
            match self.next(f).await? {
                Ev::Record(r) => {
                    let values = cli::parse_record(&r)?;
                    if header {
                        c.rows.push(values);
                    } else {
                        header = true;
                        c.names = values.iter().map(name_of).collect();
                    }
                }
                Ev::Changes(n) => {
                    c.affected = n;
                    header = false;
                }
                Ev::End(None) => return Ok(c),
                Ev::End(Some(e)) => return Err(e),
            }
        }
    }

    /// Runs one statement (prepared here) and reads its output.
    pub(crate) async fn query(&mut self, sql: &str) -> std::result::Result<Collected, String> {
        let stmt = cli::prepare(sql)?;
        let f = self.send(&[&stmt]).await?.remove(0);
        self.collect(&f).await
    }

    /// Starts the launcher and reads what it reports about the binary and the file.
    async fn launch(conn: &Arc<SshSession>, t: &Target) -> Result<(Proc, Launch)> {
        let ch = conn.handle.channel_open_session().await?;
        ch.exec(false, cli::launcher()).await?;
        let mut p = Proc {
            ch,
            conn: conn.clone(),
            pid: 0,
            token: uuid::Uuid::new_v4().simple().to_string()[..16].to_owned(),
            seq: 0,
            out: Vec::new(),
            pos: 0,
            scan: RecordScanner::default(),
            err: Vec::new(),
            total: 0,
            pending: 1,
            gone: None,
            cancels: 0,
        };
        let launched = tokio::time::timeout(CONNECT_TIMEOUT, async {
            p.write(&format!("{}\n{}\n{}\n", t.binary, t.path, t.dir)).await?;
            let (mut version, mut dir) = (None, String::new());
            loop {
                let line = p.plain_line().await?;
                if line == "rg:nobin" {
                    return Ok(Err(missing_binary(t)));
                } else if let Some(v) = line.strip_prefix("rg:version:") {
                    version = Some(v.to_owned());
                } else if let Some(d) = line.strip_prefix("rg:dir:") {
                    dir = d.to_owned();
                } else if let Some(s) = line.strip_prefix("rg:file:") {
                    let state =
                        cli::parse_file_state(s).ok_or_else(|| format!("unexpected launcher output: {line}"))?;
                    return Ok(Ok((version.unwrap_or_default(), dir, state)));
                }
                // Anything else is noise from the login shell (a profile echoing something...).
            }
        })
        .await;
        let (version_line, dir, state) = match launched {
            Err(_) => return Err(Error::msg("The SSH server didn't run the sqlite3 launcher in time (20 s)")),
            Ok(Err(e)) => {
                let stderr = String::from_utf8_lossy(&p.err).trim().to_owned();
                let detail = if stderr.is_empty() { e } else { stderr };
                return Err(Error::msg(format!(
                    "Couldn't start sqlite3 on the server (RustGrip needs a POSIX shell there): {detail}"
                )));
            }
            Ok(Ok(Err(e))) => return Err(e),
            Ok(Ok(Ok(found))) => found,
        };
        let version = cli::parse_version(&version_line).ok_or_else(|| {
            Error::msg(format!(
                "{} -version didn't print a version on the server: {}",
                t.binary,
                version_line.lines().next().unwrap_or("(nothing)")
            ))
        })?;
        if version < cli::MIN_VERSION {
            let (a, b, c) = version;
            let (x, y, z) = cli::MIN_VERSION;
            return Err(Error::msg(format!(
                "sqlite3 {a}.{b}.{c} on the server is too old: RustGrip needs {x}.{y}.{z} or later \
                 (install a newer sqlite3, or give the path of one in \"sqlite3 binary\")"
            )));
        }
        let dir = if dir.is_empty() { t.dir.clone() } else { dir };
        Ok((p, Launch { version, dir, state }))
    }

    /// Lets the launcher start sqlite3, then sets the shell up and checks the file is a database.
    /// Returns the SQLite version and journal mode.
    async fn go(&mut self, resolved: &str, access: Access) -> Result<(String, String)> {
        let started = tokio::time::timeout(CONNECT_TIMEOUT, async {
            self.write("go\n").await?;
            loop {
                let line = self.plain_line().await?;
                if let Some(pid) = line.strip_prefix("rg:pid:") {
                    self.pid = pid.trim().parse().map_err(|_| format!("unexpected launcher output: {line}"))?;
                    break;
                }
            }
            // Out of the launcher, at a known place in sqlite3's output.
            self.pending = 0;
            self.write(cli::SETUP).await?;
            self.query("PRAGMA foreign_keys = ON;").await.map_err(|e| format!("sqlite3 refused a setting: {e}"))?;
            Ok::<_, String>(())
        })
        .await;
        match started {
            Err(_) => return Err(Error::msg("sqlite3 didn't start on the server in time (20 s)")),
            Ok(Err(e)) => return Err(Error::msg(format!("Couldn't start sqlite3 on the server: {e}"))),
            Ok(Ok(())) => {}
        }
        let check = self.query("SELECT sqlite_version(), (SELECT count(*) FROM sqlite_master);").await;
        let version = match check {
            Ok(c) => c.rows.first().and_then(|r| r.first()).and_then(CliValue::text).unwrap_or_default(),
            Err(e) => {
                let hint = if access == Access::DirReadOnly && e.contains("unable to open") {
                    " (the folder isn't writable: a database in WAL mode can't be read without creating its -shm file there)"
                } else {
                    ""
                };
                return Err(Error::msg(format!("Can't read {resolved} as a SQLite database: {e}{hint}")));
            }
        };
        let journal = self
            .query("PRAGMA journal_mode;")
            .await
            .ok()
            .and_then(|c| c.rows.first().and_then(|r| r.first()).and_then(CliValue::text))
            .unwrap_or_default();
        Ok((version, journal))
    }
}

/// Runs statements between `begin` and `end` on `p`; `check` sees each one's changed-row count and
/// may refuse it. On any error, `undo` runs and the error comes back with the statement's index.
async fn framed(
    p: &mut Proc,
    statements: &[String],
    check: &mut impl FnMut(usize, u64) -> std::result::Result<(), String>,
    begin: &str,
    end: &str,
    undo: &[&str],
) -> std::result::Result<u64, (Option<usize>, String)> {
    p.query(begin).await.map_err(|e| (None, e))?;
    let mut total = 0;
    for (i, sql) in statements.iter().enumerate() {
        let outcome = match p.query(sql).await {
            Ok(c) => check(i, c.affected).map(|()| c.affected),
            Err(e) => Err(e),
        };
        match outcome {
            Ok(n) => total += n,
            Err(e) => {
                for u in undo {
                    if p.gone.is_none() {
                        let _ = p.query(u).await;
                    }
                }
                return Err((Some(i), e));
            }
        }
    }
    p.query(end).await.map_err(|e| (None, e))?;
    Ok(total)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn missing_binary(t: &Target) -> Error {
    if t.binary == "sqlite3" {
        Error::msg(format!(
            "The sqlite3 command-line tool isn't installed on the server (or isn't in the PATH of {}). \
             PHP's pdo_sqlite doesn't include it. Install it (Debian / Ubuntu: sudo apt install sqlite3, \
             RHEL / Fedora: sudo dnf install sqlite, Alpine: apk add sqlite), or give the path of a sqlite3 \
             binary in \"sqlite3 binary\".",
            t.who()
        ))
    } else {
        Error::msg(format!("{} wasn't found on the server (or isn't executable by {})", t.binary, t.who()))
    }
}

/// What testing the connection found, in words.
pub struct Opened {
    pub remote: Option<Remote>,
    pub summary: String,
    pub seen: HostKeys,
    /// The file didn't exist and was created.
    pub created: bool,
}

/// The main schema replayed in a local in-memory SQLite, to tell where result columns come from.
struct Shadow {
    db: *mut libsqlite3_sys::sqlite3,
    version: i64,
}

// SAFETY: the handle is only used behind a Mutex, one thread at a time.
unsafe impl Send for Shadow {}

impl Shadow {
    fn new(version: i64, schema: &[String]) -> Option<Shadow> {
        use libsqlite3_sys as ffi;
        let mut db = std::ptr::null_mut();
        let name = c":memory:";
        // SAFETY: plain FFI calls on a handle this struct owns.
        unsafe {
            if ffi::sqlite3_open_v2(
                name.as_ptr(),
                &mut db,
                ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE,
                std::ptr::null(),
            ) != ffi::SQLITE_OK
            {
                ffi::sqlite3_close(db);
                return None;
            }
            // The schema comes from the server: a crafted file (PRAGMA writable_schema puts any
            // text in sqlite_master.sql) or a hostile server must not reach this machine's files.
            // No database can be attached, whatever runs here...
            ffi::sqlite3_limit(db, ffi::SQLITE_LIMIT_ATTACHED, 0);
            ffi::sqlite3_set_authorizer(db, Some(deny_attach), std::ptr::null_mut());
            for sql in schema {
                // ...and each entry runs only when it is one CREATE statement of a schema object.
                if !is_schema_create(sql) {
                    continue;
                }
                let Ok(c) = std::ffi::CString::new(sql.as_str()) else { continue };
                let mut st = std::ptr::null_mut();
                let mut tail = std::ptr::null();
                if ffi::sqlite3_prepare_v2(db, c.as_ptr(), -1, &mut st, &mut tail) == ffi::SQLITE_OK
                    && !st.is_null()
                    && only_blanks(tail)
                {
                    // Tables of modules this build lacks fail: their columns stay computed.
                    ffi::sqlite3_step(st);
                }
                ffi::sqlite3_finalize(st);
            }
        }
        Some(Shadow { db, version })
    }

    /// The origin of each result column of `stmt`, as sqlx reports it for a local connection.
    fn origins(&self, stmt: &str) -> Option<Vec<Origin>> {
        use libsqlite3_sys as ffi;
        let c = std::ffi::CString::new(stmt).ok()?;
        let text = |p: *const std::ffi::c_char| {
            // SAFETY: SQLite returns NUL-terminated strings valid until the statement is finalized.
            (!p.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned())
        };
        let mut st = std::ptr::null_mut();
        // SAFETY: plain FFI calls; the statement is finalized before returning.
        unsafe {
            if ffi::sqlite3_prepare_v2(self.db, c.as_ptr(), -1, &mut st, std::ptr::null_mut()) != ffi::SQLITE_OK
                || st.is_null()
            {
                ffi::sqlite3_finalize(st);
                return None;
            }
            let n = ffi::sqlite3_column_count(st);
            let out = (0..n)
                .map(|i| {
                    match (
                        text(ffi::sqlite3_column_table_name(st, i)),
                        text(ffi::sqlite3_column_origin_name(st, i)),
                        text(ffi::sqlite3_column_database_name(st, i)),
                    ) {
                        (Some(table), Some(column), db) => Origin::Named {
                            table: match db.filter(|d| d != "main") {
                                Some(d) => format!("{d}.{table}"),
                                None => table,
                            },
                            column,
                        },
                        _ => Origin::Computed,
                    }
                })
                .collect();
            ffi::sqlite3_finalize(st);
            Some(out)
        }
    }
}

/// Whether a schema entry is the CREATE statement of a table, index, view or trigger, as SQLite
/// writes it into sqlite_master (keywords upper case, one space).
fn is_schema_create(sql: &str) -> bool {
    let up = sql.trim_start().get(..24).unwrap_or(sql.trim_start()).to_ascii_uppercase();
    [
        "CREATE TABLE ",
        "CREATE INDEX ",
        "CREATE UNIQUE INDEX ",
        "CREATE VIEW ",
        "CREATE TRIGGER ",
        "CREATE VIRTUAL TABLE ",
    ]
    .iter()
    .any(|p| up.starts_with(p))
}

/// Whether what's left after the first statement is only white space: a second statement is
/// refused, not run.
///
/// # Safety
/// `tail` is null or points into a NUL-terminated string.
unsafe fn only_blanks(tail: *const std::ffi::c_char) -> bool {
    // SAFETY: as the caller promises.
    tail.is_null() || unsafe { std::ffi::CStr::from_ptr(tail) }.to_bytes().iter().all(u8::is_ascii_whitespace)
}

/// The shadow database's authorizer: refuses ATTACH and DETACH, allows the rest.
extern "C" fn deny_attach(
    _: *mut std::ffi::c_void,
    action: std::ffi::c_int,
    _: *const std::ffi::c_char,
    _: *const std::ffi::c_char,
    _: *const std::ffi::c_char,
    _: *const std::ffi::c_char,
) -> std::ffi::c_int {
    use libsqlite3_sys as ffi;
    if action == ffi::SQLITE_ATTACH || action == ffi::SQLITE_DETACH { ffi::SQLITE_DENY } else { ffi::SQLITE_OK }
}

impl Drop for Shadow {
    fn drop(&mut self) {
        // SAFETY: the handle is owned and closed once.
        unsafe { libsqlite3_sys::sqlite3_close(self.db) };
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Console,
    Meta,
}

/// A database file on a server, used through its sqlite3 shell.
pub struct Remote {
    target: Target,
    meta_conn: Mutex<Option<Arc<SshSession>>>,
    console_conn: Mutex<Option<Arc<SshSession>>>,
    meta: Mutex<Option<Proc>>,
    console: Arc<Mutex<Option<Proc>>>,
    console_pid: std::sync::Mutex<Option<u32>>,
    cancels: AtomicU64,
    shadow: std::sync::Mutex<Option<Shadow>>,
    /// "SQLite 3.45.3", as the session's version.
    pub version: String,
    pub access: Access,
    /// The file's absolute path on the server.
    pub resolved: String,
}

const STOPPED: &str = "Query cancelled. Stopping a query ends the remote sqlite3 process: an open transaction \
                       was rolled back, and temporary tables, ATTACHed databases and PRAGMA settings were reset. \
                       The next query starts a new one.";

fn lost(why: &str) -> String {
    format!(
        "SQLite over SSH: {why}. The session will be reopened on the next query: an open transaction was \
         rolled back, and temporary tables, ATTACHed databases and PRAGMA settings are gone."
    )
}

impl Remote {
    /// Connects, starts the app's sqlite3 and checks the file. With `test`, checks without
    /// creating nor keeping anything.
    pub async fn open(cfg: &ConnectionConfig, secrets: &Secrets, known: HostKeys, test: bool) -> Result<Opened> {
        let target = Target::from(cfg, secrets, known)?;
        let create = cfg.sqlite_ssh.as_ref().is_some_and(|s| s.create);
        let (conn, seen) = target.connect().await?;
        let conn = Arc::new(conn);
        let (mut proc, launch) = Proc::launch(&conn, &target).await?;
        let resolved = if launch.dir.ends_with('/') {
            format!("{}{}", launch.dir, target.name)
        } else {
            format!("{}/{}", launch.dir, target.name)
        };
        let who = target.who();
        let (access, created) = match launch.state {
            FileState::Directory => {
                return Err(Error::msg(format!("{resolved} is a folder on the server, not a database file")));
            }
            FileState::Missing { dir_writable } => {
                if !create {
                    return Err(Error::msg(format!(
                        "{resolved} doesn't exist on the server. Check the path, or tick \"Create the database \
                         file if it doesn't exist\" to start a new database there."
                    )));
                }
                if !dir_writable {
                    return Err(Error::msg(format!(
                        "{resolved} doesn't exist, and {} can't create it: the folder {} isn't writable",
                        who, launch.dir
                    )));
                }
                if test {
                    let (a, b, c) = launch.version;
                    let _ = proc.ch.close().await;
                    return Ok(Opened {
                        remote: None,
                        summary: format!(
                            "sqlite3 {a}.{b}.{c} over SSH · {resolved} doesn't exist yet: it will be created when you connect"
                        ),
                        seen,
                        created: false,
                    });
                }
                (Access::ReadWrite, true)
            }
            FileState::Exists { readable: false, .. } => {
                return Err(Error::msg(format!(
                    "{resolved} isn't readable by {who} (check its owner and permissions with ls -l on the server)"
                )));
            }
            FileState::Exists { writable, dir_writable, .. } => (
                match (writable, dir_writable) {
                    (true, true) => Access::ReadWrite,
                    (false, _) => Access::FileReadOnly,
                    (true, false) => Access::DirReadOnly,
                },
                false,
            ),
        };
        let (version, journal) = proc.go(&resolved, access).await?;
        let mut summary = format!("SQLite {version} over SSH · {resolved}");
        if journal.eq_ignore_ascii_case("wal") {
            summary.push_str(" · WAL mode (its -wal and -shm files sit next to it)");
        }
        match access {
            Access::ReadWrite => {}
            Access::FileReadOnly => summary.push_str(&format!(" · read-only: the file isn't writable by {who}")),
            Access::DirReadOnly => summary.push_str(&format!(
                " · read-only: its folder isn't writable by {who} (SQLite writes its journal / WAL files next to the database)"
            )),
        }
        if test {
            let _ = proc.ch.close().await;
            return Ok(Opened { remote: None, summary, seen, created });
        }
        let remote = Remote {
            target,
            meta_conn: Mutex::new(Some(conn)),
            console_conn: Mutex::new(None),
            meta: Mutex::new(Some(proc)),
            console: Arc::new(Mutex::new(None)),
            console_pid: Default::default(),
            cancels: AtomicU64::new(0),
            shadow: Default::default(),
            version: summary.clone(),
            access,
            resolved,
        };
        Ok(Opened { remote: Some(remote), summary, seen, created })
    }

    async fn conn(&self, role: Role) -> Result<Arc<SshSession>> {
        let slot = if role == Role::Console { &self.console_conn } else { &self.meta_conn };
        let mut slot = slot.lock().await;
        if let Some(c) = slot.as_ref().filter(|c| !c.handle.is_closed()) {
            return Ok(c.clone());
        }
        let (conn, _) = self.target.connect().await?;
        let conn = Arc::new(conn);
        *slot = Some(conn.clone());
        Ok(conn)
    }

    async fn start(&self, role: Role) -> Result<Proc> {
        let conn = self.conn(role).await?;
        let (mut proc, launch) = Proc::launch(&conn, &self.target).await?;
        if !matches!(launch.state, FileState::Exists { readable: true, .. }) {
            let _ = proc.ch.close().await;
            return Err(Error::msg(format!(
                "{} is no longer readable on the server (moved or deleted?)",
                self.resolved
            )));
        }
        proc.go(&self.resolved, self.access).await?;
        proc.cancels = self.cancels.load(Ordering::SeqCst);
        if role == Role::Console {
            *self.console_pid.lock().unwrap_or_else(|e| e.into_inner()) = Some(proc.pid);
        }
        Ok(proc)
    }

    /// Makes `slot` hold a usable process. A process found dead (its connection dropped while
    /// idle) is reported once, as the session state went with it.
    async fn ensure<'s>(
        self: &Arc<Self>,
        slot: &'s mut Option<Proc>,
        role: Role,
    ) -> std::result::Result<&'s mut Proc, String> {
        if let Some(p) = slot.as_ref() {
            let closed = p.gone.is_some() || p.conn.handle.is_closed();
            if p.busy() || closed {
                let p = slot.take().expect("checked");
                let lost_idle = !p.busy() && p.cancels == self.cancels.load(Ordering::SeqCst);
                self.discard(p);
                if lost_idle && role == Role::Console {
                    return Err(lost("the connection was lost while the console was idle"));
                }
            }
        }
        if slot.is_none() {
            *slot = Some(self.start(role).await.map_err(|e| e.to_string())?);
        }
        Ok(slot.as_mut().expect("just set"))
    }

    /// Lets go of a process left mid-statement: closes its channel and interrupts it.
    fn discard(self: &Arc<Self>, p: Proc) {
        let me = self.clone();
        tokio::spawn(async move {
            let _ = p.ch.close().await;
            if p.busy() && p.pid != 0 && p.gone.is_none() {
                let _ = me.kill(p.pid).await;
            }
        });
    }

    /// `kill -INT <pid>` on the server, over the app's connection (never the console's).
    async fn kill(&self, pid: u32) -> Result<()> {
        let conn = self.conn(Role::Meta).await?;
        let mut ch = conn.handle.channel_open_session().await?;
        ch.exec(false, format!("kill -INT {pid}")).await?;
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(msg) = ch.wait().await {
                if matches!(msg, ChannelMsg::Close | ChannelMsg::Eof) {
                    break;
                }
            }
        })
        .await;
        Ok(())
    }

    /// Stop: interrupts the console's statement (see the module docs).
    pub async fn cancel(self: &Arc<Self>) -> Result<()> {
        if self.console.try_lock().is_ok() {
            return Ok(()); // nothing runs
        }
        self.cancels.fetch_add(1, Ordering::SeqCst);
        let pid = *self.console_pid.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pid) = pid {
            self.kill(pid).await?;
        }
        Ok(())
    }

    pub async fn close(&self) {
        for slot in [&self.meta, &*self.console] {
            if let Ok(mut s) = slot.try_lock()
                && let Some(p) = s.take()
            {
                let _ = p.ch.close().await;
            }
        }
        for slot in [&self.meta_conn, &self.console_conn] {
            if let Some(c) = slot.lock().await.take() {
                let _ = c.handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
            }
        }
    }

    // ---- the app's process -------------------------------------------------

    async fn meta_proc(self: &Arc<Self>) -> Result<MutexGuard<'_, Option<Proc>>> {
        let mut guard = self.meta.lock().await;
        self.ensure(&mut guard, Role::Meta).await.map_err(Error::msg)?;
        Ok(guard)
    }

    /// One statement on the app's process. Reads are retried once on a fresh process when the
    /// old one turns out to be dead (an SSH connection that dropped while idle).
    pub(crate) async fn query(self: &Arc<Self>, sql: &str) -> Result<Collected> {
        for attempt in 0..2 {
            let mut guard = self.meta_proc().await?;
            let p = guard.as_mut().expect("ensured");
            match p.query(sql).await {
                Ok(c) => return Ok(c),
                Err(e) if p.gone.is_some() && attempt == 0 => {
                    let _ = e;
                    continue;
                }
                Err(e) => return Err(Error::msg(e)),
            }
        }
        unreachable!("the second attempt returns")
    }

    /// `query`, with `?` parameters, every cell as text.
    pub(crate) async fn query_text(self: &Arc<Self>, sql: &str, binds: &[&str]) -> Result<Vec<Vec<Option<String>>>> {
        let binds: Vec<Option<String>> = binds.iter().map(|b| Some((*b).to_owned())).collect();
        let sql = cli::inline_binds(sql, &binds).map_err(Error::msg)?;
        let c = self.query(&sql).await?;
        Ok(c.rows.iter().map(|r| r.iter().map(CliValue::text).collect()).collect())
    }

    /// Runs statements in one transaction on the app's process. `check` sees each statement's
    /// changed-row count and may refuse it; on any error everything is rolled back.
    /// Err: (index of the failing statement, if one failed, message).
    pub(crate) async fn transaction(
        self: &Arc<Self>,
        statements: &[String],
        mut check: impl FnMut(usize, u64) -> std::result::Result<(), String>,
    ) -> std::result::Result<u64, (Option<usize>, String)> {
        let mut guard = self.meta_proc().await.map_err(|e| (None, e.to_string()))?;
        let p = guard.as_mut().expect("ensured");
        framed(p, statements, &mut check, "BEGIN;", "COMMIT;", &["ROLLBACK;"]).await
    }

    /// Statements run one by one on the app's process (no transaction): `f` gets each result.
    pub(crate) async fn with_proc<T>(self: &Arc<Self>, f: impl AsyncFnOnce(&mut Proc) -> Result<T>) -> Result<T> {
        let mut guard = self.meta_proc().await?;
        f(guard.as_mut().expect("ensured")).await
    }

    /// A script on the app's process, results collected whole (the data editor's pages).
    pub(crate) async fn script(self: &Arc<Self>, sql: &str) -> ScriptResult {
        let start = Instant::now();
        let mut guard = self.meta.lock().await;
        let mut src = RemoteSource::new(self.clone(), &mut guard, Role::Meta, sql, false);
        let mut out = ScriptResult { results: vec![], error: None, elapsed_ms: 0.0 };
        let mut set = StatementResult::default();
        while let Some(item) = src.next().await {
            match item {
                Ok(Item::Columns(c, _)) => {
                    if set.columns.is_empty() {
                        set.columns = c;
                    }
                }
                Ok(Item::Row(r)) => {
                    if set.rows.len() < super::MAX_ROWS {
                        set.rows.push(r);
                    } else {
                        set.truncated = true;
                    }
                }
                Ok(Item::Done(n)) => {
                    set.rows_affected = n;
                    out.results.push(std::mem::take(&mut set));
                }
                Err(e) => {
                    out.error = Some(e);
                    break;
                }
            }
        }
        if !set.columns.is_empty() {
            out.results.push(set);
        }
        out.elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        out
    }

    /// Streams the rows of one query (exports).
    pub(crate) async fn stream(self: &Arc<Self>, sql: &str) -> Result<RowStream<'_>> {
        let stmt = cli::prepare(sql).map_err(Error::msg)?;
        let mut guard = self.meta_proc().await?;
        let frame = guard.as_mut().expect("ensured").send(&[&stmt]).await.map_err(Error::msg)?.remove(0);
        Ok(RowStream { remote: self.clone(), guard, frame, names: None })
    }

    // ---- the console -------------------------------------------------------

    /// Whether the console's sqlite3 is inside a transaction; None when it is busy (a paused
    /// result) or can't tell. The shell has no way to read `sqlite3_get_autocommit`, so this
    /// tries `BEGIN`: refused inside a transaction, else ended at once by `COMMIT` (a deferred
    /// transaction that read nothing takes no lock and changes nothing); if that COMMIT fails,
    /// a ROLLBACK ends it, so the probe never leaves a transaction the user didn't open (and if
    /// even that fails, the state reads as open, for the user to end it). No process (never
    /// started, or ended by Stop or a dropped connection): no transaction either.
    pub(crate) async fn console_in_transaction(self: &Arc<Self>) -> Option<bool> {
        let mut slot = tokio::time::timeout(Duration::from_secs(2), self.console.lock()).await.ok()?;
        let Some(p) = slot.as_mut() else { return Some(false) };
        if p.gone.is_some() || p.conn.handle.is_closed() {
            return Some(false);
        }
        if p.busy() {
            return None;
        }
        match p.query("BEGIN;").await {
            Ok(_) => match p.query("COMMIT;").await {
                Ok(_) => Some(false),
                Err(_) => Some(p.query("ROLLBACK;").await.is_err()),
            },
            Err(e) if e.contains("within a transaction") => Some(true),
            Err(_) => None,
        }
    }

    /// One statement on the console's sqlite3 (BEGIN, COMMIT, ROLLBACK), started if needed.
    pub(crate) async fn console_exec(self: &Arc<Self>, sql: &str) -> Result<()> {
        let mut slot = self.console.lock().await;
        let p = self.ensure(&mut slot, Role::Console).await.map_err(Error::msg)?;
        p.query(sql).await.map(|_| ()).map_err(Error::msg)
    }

    /// `transaction`, on the console's sqlite3 and inside its open transaction: in a savepoint,
    /// rolled back to on any error, the transaction going on as before.
    pub(crate) async fn console_savepoint(
        self: &Arc<Self>,
        statements: &[String],
        mut check: impl FnMut(usize, u64) -> std::result::Result<(), String>,
    ) -> std::result::Result<u64, (Option<usize>, String)> {
        let mut slot = self.console.lock().await;
        let p = self.ensure(&mut slot, Role::Console).await.map_err(|e| (None, e))?;
        let undo = ["ROLLBACK TO rustgrip_edit;", "RELEASE rustgrip_edit;"];
        framed(p, statements, &mut check, "SAVEPOINT rustgrip_edit;", "RELEASE rustgrip_edit;", &undo).await
    }

    /// Runs a console script (see `paging::run`): same pausing past the row cap.
    pub(crate) async fn run_console(
        self: &Arc<Self>,
        cursors: &paging::Cursors,
        waiting: paging::Waiting<'_>,
        sql: String,
    ) -> ScriptResult {
        let mut guard = self.console.clone().lock_owned().await;
        drop(waiting);
        let start = Instant::now();
        let (id, cursors) = (cursors.next(), cursors.clone());
        let (first_tx, first_rx) = oneshot::channel();
        let me = self.clone();
        tokio::spawn(async move {
            // A whole result is handed over once the console is free again: Stop sees nothing
            // running and leaves the process alone. A paused one (a cursor) right away: the
            // console stays held while its rows are read.
            let (tx, mut rx) = oneshot::channel::<ScriptResult>();
            let mut whole = None;
            let mut first_tx = Some(first_tx);
            {
                let mut src = RemoteSource::new(me, &mut guard, Role::Console, &sql, true);
                let drive = paging::drive(&mut src, &cursors, id, start, tx);
                tokio::pin!(drive);
                let mut received = false;
                loop {
                    tokio::select! {
                        () = &mut drive => break,
                        r = &mut rx, if !received => {
                            received = true;
                            match r {
                                Ok(r) if r.results.iter().any(|set| set.cursor.is_some()) => {
                                    if let Some(f) = first_tx.take() {
                                        let _ = f.send(r);
                                    }
                                }
                                Ok(r) => whole = Some(r),
                                Err(_) => {}
                            }
                        }
                    }
                }
                if !received {
                    whole = rx.try_recv().ok();
                }
            }
            drop(guard);
            if let (Some(f), Some(r)) = (first_tx, whole) {
                let _ = f.send(r);
            }
        });
        paging::first(first_rx, start).await
    }

    fn origins(&self, version: Option<i64>, schema: Option<Vec<String>>, stmt: &str) -> Vec<Origin> {
        let mut shadow = self.shadow.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(v), Some(schema)) = (version, schema)
            && shadow.as_ref().is_none_or(|s| s.version != v)
        {
            *shadow = Shadow::new(v, &schema);
        }
        shadow.as_ref().and_then(|s| s.origins(stmt)).unwrap_or_default()
    }

    fn shadow_version(&self) -> i64 {
        self.shadow.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(-1, |s| s.version)
    }
}

/// The rows of one query, read as they come (holds the app's process).
pub(crate) struct RowStream<'a> {
    remote: Arc<Remote>,
    guard: MutexGuard<'a, Option<Proc>>,
    frame: Framing,
    names: Option<Vec<String>>,
}

impl RowStream<'_> {
    pub fn names(&self) -> &[String] {
        self.names.as_deref().unwrap_or_default()
    }

    pub async fn next(&mut self) -> Result<Option<Vec<CliValue>>> {
        let p = self.guard.as_mut().expect("held");
        loop {
            match p.next(&self.frame).await.map_err(Error::msg)? {
                Ev::Record(r) => {
                    let values = cli::parse_record(&r).map_err(Error::msg)?;
                    if self.names.is_none() {
                        self.names = Some(values.iter().map(name_of).collect());
                    } else {
                        return Ok(Some(values));
                    }
                }
                Ev::Changes(_) => {}
                Ev::End(None) => return Ok(None),
                Ev::End(Some(e)) => return Err(Error::msg(e)),
            }
        }
    }
}

impl Drop for RowStream<'_> {
    fn drop(&mut self) {
        if self.guard.as_ref().is_some_and(|p| p.busy()) {
            let p = self.guard.take().expect("checked");
            self.remote.discard(p);
        }
    }
}

/// The statement being read.
struct Current {
    frame: Framing,
    /// Names and declared types from the probe.
    probe: Vec<(String, String)>,
    origins: Vec<Origin>,
    names: Option<Vec<String>>,
    described: bool,
}

/// A script run statement by statement on a remote process, as a paging [`Source`].
struct RemoteSource<'a> {
    remote: Arc<Remote>,
    slot: &'a mut Option<Proc>,
    role: Role,
    pieces: VecDeque<String>,
    cancels: u64,
    with_origins: bool,
    current: Option<Current>,
    queue: VecDeque<Item>,
}

impl<'a> RemoteSource<'a> {
    fn new(remote: Arc<Remote>, slot: &'a mut Option<Proc>, role: Role, sql: &str, with_origins: bool) -> Self {
        let cancels = remote.cancels.load(Ordering::SeqCst);
        RemoteSource {
            remote,
            slot,
            role,
            pieces: cli::split_script(sql).into(),
            cancels,
            with_origins,
            current: None,
            queue: VecDeque::new(),
        }
    }

    /// Why the process ended, in words; drops it (the next query starts a new one).
    fn failed(&mut self, e: String) -> String {
        let gone = self.slot.as_ref().is_none_or(|p| p.gone.is_some());
        if !gone {
            return e;
        }
        if let Some(p) = self.slot.take() {
            self.remote.discard(p);
        }
        if self.remote.cancels.load(Ordering::SeqCst) != self.cancels { STOPPED.to_owned() } else { lost(&e) }
    }

    /// Sends the statement, with its probe for a query, and reads the probe's answers.
    async fn begin(&mut self, stmt: String) -> std::result::Result<(), String> {
        let probe_it = cli::is_query(&stmt);
        let p = self.remote.ensure(self.slot, self.role).await?;
        if !probe_it {
            let frame = p.send(&[&stmt]).await?.remove(0);
            self.current = Some(Current { frame, probe: vec![], origins: vec![], names: None, described: false });
            return Ok(());
        }
        let view = format!("rg_probe_{}", p.token);
        let known = self.remote.shadow_version();
        let probe = [
            "SELECT schema_version FROM pragma_schema_version;".to_owned(),
            format!(
                "SELECT sql FROM main.sqlite_master WHERE sql IS NOT NULL AND \
                 (SELECT schema_version FROM pragma_schema_version) <> {known} ORDER BY rowid;"
            ),
            format!("CREATE TEMP VIEW \"{view}\" AS {}\n;", cli::body(&stmt)),
            format!("SELECT name, type FROM pragma_table_info('{view}', 'temp');"),
            format!("DROP VIEW IF EXISTS temp.\"{view}\";"),
        ];
        let mut all: Vec<&str> = probe.iter().map(String::as_str).collect();
        all.push(&stmt);
        let mut frames = p.send(&all).await?;
        let frame = frames.pop().expect("the statement's");
        let mut answers = Vec::new();
        for f in &frames {
            match p.collect(f).await {
                Ok(c) => answers.push(Some(c)),
                Err(_) if p.gone.is_none() => answers.push(None),
                Err(e) => return Err(e),
            }
        }
        let version = answers[0].as_ref().and_then(|c| c.rows.first()?.first().cloned()).and_then(|v| match v {
            CliValue::Int(n) => Some(n),
            _ => None,
        });
        let schema = answers[1]
            .as_ref()
            .map(|c| c.rows.iter().filter_map(|r| r.first().and_then(CliValue::text)).collect::<Vec<_>>());
        let probe = match (&answers[2], &answers[3]) {
            (Some(_), Some(c)) => c
                .rows
                .iter()
                .map(|r| (r.first().map(name_of).unwrap_or_default(), r.get(1).map(name_of).unwrap_or_default()))
                .collect(),
            _ => vec![],
        };
        let origins = if self.with_origins { self.remote.origins(version, schema, &stmt) } else { vec![] };
        self.current = Some(Current { frame, probe, origins, names: None, described: false });
        Ok(())
    }

    fn columns(cur: &Current, row: Option<&[CliValue]>) -> (Vec<ColumnMeta>, Vec<Origin>) {
        let names: Vec<String> = match &cur.names {
            Some(n) => n.clone(),
            None => cur.probe.iter().map(|(n, _)| n.clone()).collect(),
        };
        let probe_fits = cur.probe.len() == names.len();
        let columns = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let declared =
                    cur.probe.get(i).filter(|_| probe_fits).map(|(_, t)| t.clone()).filter(|t| !t.is_empty());
                let type_name = declared
                    .or_else(|| row.and_then(|r| r.get(i)).map(|v| v.type_name().to_owned()))
                    .unwrap_or_default();
                ColumnMeta { name: name.clone(), type_name }
            })
            .collect();
        let origins =
            if cur.origins.len() == names.len() { cur.origins.clone() } else { vec![Origin::Computed; names.len()] };
        (columns, origins)
    }

    /// Reads one event of the current statement into the queue.
    async fn step(&mut self) -> std::result::Result<(), String> {
        let p = self.slot.as_mut().ok_or("the sqlite3 process is gone")?;
        let cur = self.current.as_mut().expect("a statement runs");
        match p.next(&cur.frame).await? {
            Ev::Record(r) => {
                let values = cli::parse_record(&r)?;
                if cur.names.is_none() {
                    cur.names = Some(values.iter().map(name_of).collect());
                    return Ok(());
                }
                if !cur.described {
                    cur.described = true;
                    let (c, o) = Self::columns(cur, Some(&values));
                    self.queue.push_back(Item::Columns(c, o));
                }
                self.queue.push_back(Item::Row(values.into_iter().map(to_json).collect()));
            }
            Ev::Changes(n) => {
                if !cur.described && !cur.probe.is_empty() {
                    let (c, o) = Self::columns(cur, None);
                    self.queue.push_back(Item::Columns(c, o));
                }
                self.queue.push_back(Item::Done(n));
                // Should the shell run a second statement from the same text, it's a new result.
                cur.names = None;
                cur.described = false;
                cur.probe.clear();
            }
            Ev::End(None) => self.current = None,
            Ev::End(Some(e)) => {
                self.current = None;
                return Err(e);
            }
        }
        Ok(())
    }
}

impl Source for RemoteSource<'_> {
    async fn next(&mut self) -> Option<std::result::Result<Item, String>> {
        loop {
            if let Some(item) = self.queue.pop_front() {
                return Some(Ok(item));
            }
            if self.current.is_none() {
                let piece = self.pieces.pop_front()?;
                let stmt = match cli::prepare(&piece) {
                    Ok(s) => s,
                    Err(e) => return Some(Err(e)),
                };
                if let Err(e) = self.begin(stmt).await {
                    return Some(Err(self.failed(e)));
                }
                continue;
            }
            if let Err(e) = self.step().await {
                return Some(Err(self.failed(e)));
            }
        }
    }
}

impl Drop for RemoteSource<'_> {
    fn drop(&mut self) {
        // Released mid-statement (Stop, a paused result let go): that process can't be reused.
        if self.slot.as_ref().is_some_and(|p| p.busy()) {
            let p = self.slot.take().expect("checked");
            self.remote.discard(p);
        }
    }
}

#[cfg(test)]
mod shadow_tests {
    use super::*;

    fn named(table: &str, column: &str) -> Origin {
        Origin::Named { table: table.into(), column: column.into() }
    }

    #[test]
    fn replays_the_schema() {
        let schema = [
            "CREATE TABLE users(id INTEGER PRIMARY KEY, name TEXT)",
            "CREATE UNIQUE INDEX users_name ON users(name)",
            "CREATE VIEW names AS SELECT name FROM users",
            "CREATE TRIGGER t AFTER INSERT ON users BEGIN UPDATE users SET name = name; END",
            "CREATE TABLE sqlite_sequence(name,seq)",
        ]
        .map(String::from);
        let shadow = Shadow::new(1, &schema).unwrap();
        assert_eq!(shadow.origins("SELECT name, 1 FROM users").unwrap(), [named("users", "name"), Origin::Computed]);
        assert_eq!(shadow.origins("SELECT name FROM names").unwrap(), [named("users", "name")]);
    }

    #[test]
    fn a_hostile_schema_writes_no_file() {
        let dir = std::env::temp_dir().join(format!("rustgrip-shadow-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |n: &str| dir.join(n).to_string_lossy().replace('\\', "/");
        let (a, b, c) = (file("attached.db"), file("vacuum.db"), file("second.db"));
        let schema = [
            format!("CREATE TABLE t(a); ATTACH '{a}' AS x; CREATE TABLE x.t(a)"),
            format!("ATTACH '{c}' AS y"),
            format!("VACUUM INTO '{b}'"),
            format!("CREATE TABLE u(a)  ;  VACUUM INTO '{b}'"),
            "CREATE TABLE ok(a)".to_string(),
        ];
        let shadow = Shadow::new(1, &schema).unwrap();
        for f in [&a, &b, &c] {
            assert!(!std::path::Path::new(f).exists(), "{f} was written");
        }
        // The entries with a second statement didn't run at all; the plain one did.
        assert!(shadow.origins("SELECT a FROM t").is_none());
        assert!(shadow.origins("SELECT a FROM u").is_none());
        assert_eq!(shadow.origins("SELECT a FROM ok").unwrap(), [named("ok", "a")]);
        // Nor can a statement attach once the schema is in.
        assert!(shadow.origins(&format!("ATTACH '{a}' AS z")).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn recognizes_schema_entries() {
        assert!(is_schema_create("CREATE TABLE t(a)"));
        assert!(is_schema_create("create virtual table f using fts5(x)"));
        assert!(is_schema_create("  CREATE UNIQUE INDEX i ON t(a)"));
        assert!(!is_schema_create("ATTACH 'x' AS y"));
        assert!(!is_schema_create("VACUUM INTO 'x'"));
        assert!(!is_schema_create("CREATE TABLEx"));
        assert!(!is_schema_create(""));
    }
}
