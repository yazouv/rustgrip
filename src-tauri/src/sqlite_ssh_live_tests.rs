//! SQLite over SSH against a real server: skipped unless `RUSTGRIP_TEST_SQLITE_SSH` names one
//! (`127.0.0.1:52222`), with `RUSTGRIP_TEST_SQLITE_SSH_USER` / `RUSTGRIP_TEST_SQLITE_SSH_PASSWORD`
//! (and optionally `RUSTGRIP_TEST_SQLITE_SSH_KEY`, a private key the server accepts). The server
//! needs `sh`, `sqlite3` and a writable home: each test works in its own folder `~/rgtest/<uuid>`.
//! See the README for a Docker container that fits.

use std::time::Duration;

use serde_json::Value;

use super::sqlite_ssh::Remote;
use super::*;
use crate::config::{Secrets, SqliteSsh, SshAuth, SshConfig};
use crate::tunnel::{self, HostKeys};

pub(super) struct Server {
    ssh: SshConfig,
    secrets: Secrets,
}

pub(super) fn server() -> Option<Server> {
    let addr = std::env::var("RUSTGRIP_TEST_SQLITE_SSH").ok()?;
    let (host, port) = addr.rsplit_once(':').unwrap_or((&addr, "22"));
    Some(Server {
        ssh: SshConfig {
            host: host.into(),
            port: port.parse().unwrap(),
            user: std::env::var("RUSTGRIP_TEST_SQLITE_SSH_USER").unwrap_or_else(|_| "rg".into()),
            auth: SshAuth::Password,
            jump: None,
        },
        secrets: Secrets { ssh_secret: std::env::var("RUSTGRIP_TEST_SQLITE_SSH_PASSWORD").ok(), ..Default::default() },
    })
}

/// Runs a shell command on the server, returns its stdout and stderr.
async fn sh(srv: &Server, cmd: &str) -> String {
    let (s, _) = tunnel::connect(&srv.ssh, &srv.secrets, HostKeys::default()).await.unwrap();
    let mut ch = s.handle.channel_open_session().await.unwrap();
    ch.exec(true, cmd).await.unwrap();
    let mut out = Vec::new();
    while let Some(msg) = ch.wait().await {
        match msg {
            russh::ChannelMsg::Data { data } | russh::ChannelMsg::ExtendedData { data, .. } => {
                out.extend_from_slice(&data)
            }
            russh::ChannelMsg::Close | russh::ChannelMsg::Eof => break,
            _ => {}
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A folder of its own on the server, relative to the home.
async fn workdir(srv: &Server) -> String {
    let dir = format!("rgtest/{}", uuid::Uuid::new_v4().simple());
    sh(srv, &format!("mkdir -p {dir}")).await;
    dir
}

fn cfg(srv: &Server, path: &str) -> ConnectionConfig {
    let mut c = super::tests::sqlite_cfg(std::path::Path::new(path));
    c.file_path = Some(path.into());
    c.ssh = Some(srv.ssh.clone());
    c.sqlite_ssh = Some(SqliteSsh::default());
    c
}

async fn open(srv: &Server, c: &ConnectionConfig) -> Result<Session> {
    let opened = Remote::open(c, &srv.secrets, HostKeys::default(), false).await?;
    Ok(Session::from_remote(opened.remote.unwrap()))
}

async fn test(srv: &Server, c: &ConnectionConfig) -> Result<String> {
    Ok(Remote::open(c, &srv.secrets, HostKeys::default(), true).await?.summary)
}

/// A new database in its own folder, created over SSH.
pub(super) async fn fresh(srv: &Server) -> (Session, String) {
    let dir = workdir(srv).await;
    let mut c = cfg(srv, &format!("~/{dir}/t.db"));
    c.sqlite_ssh = Some(SqliteSsh { binary: None, create: true });
    (open(srv, &c).await.unwrap(), dir)
}

async fn run(s: &Session, sql: &str) -> ScriptResult {
    tokio::time::timeout(Duration::from_secs(60), s.execute(sql.into(), None)).await.expect("no hang")
}

async fn local() -> (Session, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("rustgrip-sqlssh-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    (Session::open(&super::tests::sqlite_cfg(&dir.join("t.db")), None, None).await.unwrap(), dir)
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_checks() {
    let Some(srv) = server() else { return };
    let dir = workdir(&srv).await;
    sh(&srv, &format!("cd {dir} && sqlite3 ok.db 'CREATE TABLE t(x)' && cp ok.db ro.db && chmod a-w ro.db && mkdir locked && sqlite3 locked/db.sqlite 'CREATE TABLE t(x)' && chmod a-w locked && printf 'not a db at all' > junk.db && printf '#!/bin/sh\\necho \"3.7.17 2013-05-20 00:56:22\"\\n' > old-sqlite3 && chmod +x old-sqlite3")).await;

    let ok = test(&srv, &cfg(&srv, &format!("~/{dir}/ok.db"))).await.unwrap();
    assert!(ok.starts_with("SQLite 3."), "{ok}");
    assert!(ok.contains(&format!("/{dir}/ok.db")) && ok.contains(" · /"), "the resolved absolute path: {ok}");
    assert!(!ok.contains("read-only"), "{ok}");
    // A relative path is relative to the home, as ~/.
    assert_eq!(test(&srv, &cfg(&srv, &format!("{dir}/ok.db"))).await.unwrap(), ok);

    let missing = test(&srv, &cfg(&srv, &format!("~/{dir}/nope.db"))).await.unwrap_err().to_string();
    assert!(missing.contains("doesn't exist") && missing.contains("Create the database"), "{missing}");
    let mut create = cfg(&srv, &format!("~/{dir}/new.db"));
    create.sqlite_ssh = Some(SqliteSsh { binary: None, create: true });
    let will = test(&srv, &create).await.unwrap();
    assert!(will.contains("will be created"), "{will}");
    assert_eq!(
        sh(&srv, &format!("ls {dir}/new.db 2>&1 >/dev/null | wc -l")).await.trim(),
        "1",
        "a test creates nothing"
    );
    let s = open(&srv, &create).await.unwrap();
    s.close().await;
    assert_eq!(sh(&srv, &format!("test -f {dir}/new.db && echo yes")).await.trim(), "yes");

    let ro = test(&srv, &cfg(&srv, &format!("~/{dir}/ro.db"))).await.unwrap();
    assert!(ro.contains("read-only: the file isn't writable"), "{ro}");
    let locked = test(&srv, &cfg(&srv, &format!("~/{dir}/locked/db.sqlite"))).await.unwrap();
    assert!(locked.contains("read-only: its folder isn't writable"), "{locked}");
    let s = open(&srv, &cfg(&srv, &format!("~/{dir}/ro.db"))).await.unwrap();
    assert_eq!(run(&s, "SELECT count(*) FROM t").await.error, None, "reads work");
    let write = run(&s, "INSERT INTO t VALUES (1)").await.error.unwrap();
    assert!(write.contains("readonly"), "{write}");
    s.close().await;

    let junk = test(&srv, &cfg(&srv, &format!("~/{dir}/junk.db"))).await.unwrap_err().to_string();
    assert!(junk.contains("isn't a SQLite database") || junk.contains("not a database"), "{junk}");
    let folder = test(&srv, &cfg(&srv, &format!("~/{dir}/locked"))).await.unwrap_err().to_string();
    assert!(folder.contains("is a folder"), "{folder}");

    let mut nobin = cfg(&srv, &format!("~/{dir}/ok.db"));
    nobin.sqlite_ssh = Some(SqliteSsh { binary: Some("no-such-sqlite3".into()), create: false });
    let e = test(&srv, &nobin).await.unwrap_err().to_string();
    assert!(e.contains("no-such-sqlite3 wasn't found"), "{e}");
    let mut old = nobin.clone();
    old.sqlite_ssh = Some(SqliteSsh { binary: Some(format!("./{dir}/old-sqlite3")), create: false });
    let e = test(&srv, &old).await.unwrap_err().to_string();
    assert!(e.contains("3.7.17 on the server is too old") && e.contains("3.28.0"), "{e}");

    // Hostile names: quotes, spaces, $, ;, backquotes, a leading dash.
    let hostile = "it's a \"dir\" $HOME; `id` & -x";
    let quoted = hostile.replace('\'', "'\\''");
    sh(&srv, &format!("mkdir -p '{dir}/{quoted}' && sqlite3 '{dir}/{quoted}/-db $(id).sqlite' 'CREATE TABLE ok(x)'"))
        .await;
    let s = open(&srv, &cfg(&srv, &format!("~/{dir}/{hostile}/-db $(id).sqlite"))).await.unwrap();
    assert_eq!(s.tables("main").await.unwrap()[0].name, "ok");
    assert!(s.version.contains(&format!("/{dir}/{hostile}/-db $(id).sqlite")), "{}", s.version);
    s.close().await;
    assert!(sh(&srv, &format!("ls -A {dir}")).await.lines().count() >= 6, "nothing else was created");

    // Key authentication, when a key is given.
    if let Ok(key) = std::env::var("RUSTGRIP_TEST_SQLITE_SSH_KEY") {
        let mut c = cfg(&srv, &format!("~/{dir}/ok.db"));
        c.ssh.as_mut().unwrap().auth = SshAuth::Key { path: key };
        let opened = Remote::open(&c, &Secrets::default(), HostKeys::default(), true).await.unwrap();
        assert!(opened.summary.starts_with("SQLite 3."));
    }
    sh(&srv, &format!("chmod -R u+w {dir} && rm -rf {dir}")).await;
}

/// The same script, local and remote: every value comes back the same, byte for byte.
const VALUES: &str = "CREATE TABLE v (id INTEGER PRIMARY KEY, i INTEGER, r REAL, t TEXT, b BLOB, d DATETIME);
INSERT INTO v (i, r, t, b, d) VALUES
  (9223372036854775807, 0.1, 'NULL', x'00ff41', '2024-01-02 10:00:00'),
  (-9007199254740993, 1e300 * 1e300, 'it''s
multi\\nline' || char(13) || 'é😀 ' || char(1), x'', NULL),
  (NULL, -1.0 / 3, '', randomblob(64), 'x'),
  (42, 2.0, '  \"quoted\"  ', CAST('text as blob' AS BLOB), '');
SELECT * FROM v ORDER BY id;
SELECT hex(b), length(t), typeof(t) FROM v ORDER BY id;
SELECT * FROM v WHERE 0;
SELECT 1 AS a, 2 AS a, NULL AS n, 1.5e-7 AS small;";

#[tokio::test(flavor = "multi_thread")]
async fn values_match_local_sqlite() {
    let Some(srv) = server() else { return };
    let (s, dir) = fresh(&srv).await;
    let r = run(&s, VALUES).await;
    assert_eq!(r.error, None);
    // The random blob: the same bytes on both sides.
    let random = run(&s, "SELECT quote(b) FROM v WHERE id = 3").await.results[0].rows[0][0].clone();
    let values = VALUES.replace("randomblob(64)", random.as_str().unwrap());

    let (l, ldir) = local().await;
    let local_r = l.execute(values, None).await;
    assert_eq!(local_r.error, None);
    assert_eq!(r.results.len(), local_r.results.len());
    for (i, (a, b)) in r.results.iter().zip(&local_r.results).enumerate() {
        assert_eq!(a.rows, b.rows, "result {i}");
        assert_eq!(a.rows_affected, b.rows_affected, "result {i}");
        if !b.columns.is_empty() {
            let names = |x: &StatementResult| x.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
            assert_eq!(names(a), names(b), "result {i}");
        }
    }
    let sel = &r.results[2];
    assert_eq!(
        sel.columns.iter().map(|c| c.type_name.as_str()).collect::<Vec<_>>(),
        ["INTEGER", "INTEGER", "REAL", "TEXT", "BLOB", "DATETIME"],
        "declared types, as local SQLite reports them"
    );
    assert_eq!(sel.rows[0][1], Value::from("9223372036854775807"), "beyond 2^53: a string");
    assert_eq!(sel.rows[0][3], Value::from("NULL"), "the text 'NULL' isn't NULL");
    assert_eq!(sel.rows[2][1], Value::Null);
    assert_eq!(sel.rows[1][2], Value::from("inf"));
    assert_eq!(sel.rows[1][3], Value::from("it's\nmulti\\nline\ré😀 \u{1}"));
    assert_eq!(sel.rows[0][4], Value::from("0x00FF41 (3 bytes)"));
    // No row: the columns still come, with their declared types.
    let empty = &r.results[4];
    assert!(empty.rows.is_empty());
    assert_eq!(empty.columns.len(), 6);
    assert_eq!(empty.columns[5].type_name, "DATETIME");
    assert_eq!(r.results[5].columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["a", "a", "n", "small"]);
    assert_eq!(r.results[5].rows[0][3], Value::from(1.5e-7));

    // An empty result of a pragma / an expression query.
    let r = run(&s, "SELECT name FROM pragma_table_info('nope'); SELECT 1 AS one WHERE 0;").await;
    assert_eq!(r.error, None);
    assert_eq!(r.results.len(), 2, "{:?}", r.results.iter().map(|x| x.columns.len()).collect::<Vec<_>>());
    assert_eq!(r.results[0].columns[0].name, "name");
    assert_eq!(r.results[1].columns.len(), 1);
    l.close().await;
    let _ = std::fs::remove_dir_all(ldir);
    s.close().await;
    sh(&srv, &format!("rm -rf {dir}")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn scripts_errors_and_session_state() {
    let Some(srv) = server() else { return };
    let (s, dir) = fresh(&srv).await;
    let r = run(&s, "CREATE TABLE a (x); INSERT INTO a VALUES (1), (2); SELECT * FROM nope; INSERT INTO a VALUES (3);")
        .await;
    assert_eq!(r.results.len(), 2, "results before the failing statement are kept");
    assert_eq!(r.results[1].rows_affected, 2);
    assert_eq!(r.error.as_deref(), Some("no such table: nope"));
    assert_eq!(run(&s, "SELECT count(*) FROM a").await.results[0].rows[0][0], Value::from(2), "nothing ran after it");
    let syntax = run(&s, "SELEC 1").await.error.unwrap();
    assert_eq!(syntax, "near \"SELEC\": syntax error");
    assert!(run(&s, ".tables").await.error.unwrap().contains("dot-commands"));
    assert!(run(&s, "SELECT 'open").await.error.unwrap().contains("incomplete"));
    assert_eq!(run(&s, "SELECT 1 -- no semicolon").await.results[0].rows[0][0], Value::from(1));

    // The console keeps its state from one run to the next.
    run(&s, "CREATE TEMP TABLE scratch (v); INSERT INTO scratch VALUES ('kept'); PRAGMA foreign_keys = OFF;").await;
    run(&s, "ATTACH ':memory:' AS other").await;
    run(&s, "BEGIN; INSERT INTO a VALUES (99);").await;
    let r = run(
        &s,
        "SELECT v FROM scratch; PRAGMA foreign_keys; SELECT name FROM pragma_database_list WHERE name = 'other';",
    )
    .await;
    assert_eq!(r.error, None);
    assert_eq!(r.results[0].rows[0][0], Value::from("kept"));
    assert_eq!(r.results[1].rows[0][0], Value::from(0));
    assert_eq!(r.results[2].rows.len(), 1);
    // The app's own process doesn't see the console's open transaction.
    assert_eq!(s.fetch_table(page("a")).await.unwrap().total, Some(2));
    run(&s, "ROLLBACK").await;
    assert_eq!(run(&s, "SELECT count(*) FROM a").await.results[0].rows[0][0], Value::from(2));

    // Editable results: the source table is found through the local shadow schema.
    run(&s, "CREATE TABLE u (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO u (name) VALUES ('ada');").await;
    let r = run(&s, "SELECT name, id FROM u").await;
    let src = r.results[0].source.as_ref().expect("editable");
    assert_eq!((src.table.as_str(), src.key.clone()), ("u", vec!["id".to_owned()]));
    assert_eq!(run(&s, "SELECT count(*) FROM u").await.results[0].read_only, Some(result_source::ReadOnly::Computed));
    s.close().await;
    sh(&srv, &format!("rm -rf {dir}")).await;
}

fn page(table: &str) -> TableQuery {
    TableQuery {
        namespace: "main".into(),
        table: table.into(),
        filter: None,
        order_by: Some(OrderBy { column: "rowid".into(), desc: false }),
        limit: 100,
        offset: 0,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn data_editor_quotes_every_value() {
    let Some(srv) = server() else { return };
    let (s, dir) = fresh(&srv).await;
    run(&s, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, n INTEGER); INSERT INTO t (name, n) VALUES ('a', 1), ('b', 2);").await;
    let hostile = [
        "it's",
        "'); DROP TABLE t; --",
        "line\n.shell touch /tmp/pwned\nnext",
        "nul\0byte",
        "\\ backslash ? ?1 $1 :x",
        "é😀\r\n",
    ];
    let kv = |c: &str, v: Option<&str>| KeyValue { column: c.into(), value: v.map(Into::into) };
    let changes = TableChanges {
        inserts: hostile.iter().map(|h| vec![kv("name", Some(h)), kv("n", Some("7"))]).collect(),
        updates: vec![CellEdit { key: vec![kv("id", Some("1"))], column: "name".into(), value: Some("x'y".into()) }],
        deletes: vec![vec![kv("id", Some("2"))]],
    };
    assert_eq!(s.apply_changes("main", "t", changes).await.unwrap(), 2 + hostile.len() as u64);
    let p = s.fetch_table(page("t")).await.unwrap();
    assert_eq!(p.total, Some(1 + hostile.len() as u64));
    // Stored byte for byte (read back as hex: the shell cuts text at a NUL when printing it).
    let stored = run(&s, "SELECT hex(name) FROM t ORDER BY rowid").await;
    let hex = |s: &str| s.bytes().map(|b| format!("{b:02X}")).collect::<String>();
    let mut expected = vec![Value::from(hex("x'y"))];
    expected.extend(hostile.iter().map(|h| Value::from(hex(h))));
    assert_eq!(stored.results[0].rows.iter().map(|r| r[0].clone()).collect::<Vec<_>>(), expected);
    assert_eq!(p.result.rows[3][1], Value::from(hostile[2]));
    assert_eq!(p.result.rows[1][2], Value::from(7), "text bound into an INTEGER column gets its affinity");
    assert_eq!(p.result.columns[2].type_name, "INTEGER");
    assert!(sh(&srv, "ls /tmp/pwned 2>&1").await.contains("No such file"));

    // A key matching no row rolls everything back.
    let bad = TableChanges {
        inserts: vec![vec![kv("name", Some("ghost"))]],
        deletes: vec![vec![kv("id", Some("999"))]],
        ..Default::default()
    };
    let e = s.apply_changes("main", "t", bad).await.unwrap_err().to_string();
    assert!(e.contains("matched 0 rows") && e.ends_with("Nothing was saved."), "{e}");
    let dup = TableChanges { inserts: vec![vec![kv("id", Some("1"))]], ..Default::default() };
    let e = s.apply_changes("main", "t", dup).await.unwrap_err().to_string();
    assert!(e.starts_with("Row insert failed: UNIQUE constraint failed"), "{e}");
    assert_eq!(s.fetch_table(page("t")).await.unwrap().total, Some(1 + hostile.len() as u64));
    let empty = s.fetch_table(TableQuery { filter: Some("n > 100".into()), ..page("t") }).await.unwrap();
    assert_eq!((empty.total, empty.result.columns.len()), (Some(0), 3));

    // Structure: DDL in one transaction, the rebuild procedure, introspection, DDL view.
    s.run_ddl(vec![
        "ALTER TABLE t ADD COLUMN flag INTEGER NOT NULL DEFAULT 7".into(),
        "CREATE INDEX t_n ON t (n)".into(),
    ])
    .await
    .unwrap();
    let err = s.run_ddl(vec!["ALTER TABLE t ADD COLUMN z".into(), "ALTER TABLE nope ADD COLUMN y".into()]).await;
    assert!(err.unwrap_err().to_string().starts_with("Statement 2 failed"));
    assert_eq!(s.columns("main", "t").await.unwrap().len(), 4);
    let spec = rebuild::RebuildSpec {
        columns: vec![rebuild::ColumnChange {
            orig: Some("n".into()),
            name: "n".into(),
            data_type: Some("REAL".into()),
            ..Default::default()
        }],
        drop_columns: vec!["flag".into()],
        ..Default::default()
    };
    let plan = s.sqlite_rebuild("main", "t", spec, true).await.unwrap();
    assert!(plan.script.iter().any(|l| l.contains("_rustgrip_new_t")));
    let cols = s.columns("main", "t").await.unwrap();
    assert_eq!(
        cols.iter().map(|c| (c.name.as_str(), c.data_type.as_str())).collect::<Vec<_>>(),
        [("id", "INTEGER"), ("name", "TEXT"), ("n", "REAL")]
    );
    assert!(s.table_ddl("main", "t").await.unwrap().contains("CREATE INDEX t_n"));
    assert_eq!(s.meta_strings("PRAGMA foreign_keys", &[]).await.unwrap()[0][0].as_deref(), Some("1"));
    let snap = s.schema_snapshot("main").await.unwrap();
    assert_eq!(snap.tables.len(), 1);
    assert_eq!(s.schema_graph("main").await.unwrap().tables[0].columns.len(), 3);

    // Export, dump, CSV import (files on this machine).
    let ldir = std::env::temp_dir().join(format!("rustgrip-sqlssh-io-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&ldir).unwrap();
    let out = ldir.join("t.csv").to_string_lossy().into_owned();
    let n = s
        .export_table(transfer::ExportRequest {
            namespace: "main".into(),
            table: "t".into(),
            filter: None,
            format: transfer::ExportFormat::Csv,
            path: out.clone(),
            safe_csv: false,
        })
        .await
        .unwrap();
    assert_eq!(n, 1 + hostile.len() as u64);
    assert!(std::fs::read_to_string(&out).unwrap().contains("\"line\n.shell touch /tmp/pwned\nnext\""));
    let dump = ldir.join("dump.sql").to_string_lossy().into_owned();
    s.dump_schema("main", &dump, true).await.unwrap();
    let (l, lsdir) = local().await;
    assert_eq!(l.execute(std::fs::read_to_string(&dump).unwrap(), None).await.error, None, "the dump restores locally");
    assert_eq!(l.execute("SELECT count(*) FROM t".into(), None).await.results[0].rows[0][0], Value::from(7));
    let csv = ldir.join("in.csv");
    std::fs::write(&csv, "name,n\n\"quote'd\",1\n\"multi\nline\",2\n").unwrap();
    let imported = s
        .import_csv(transfer::CsvImport {
            namespace: "main".into(),
            table: "t".into(),
            path: csv.to_string_lossy().into_owned(),
            delimiter: ",".into(),
            header: true,
            mapping: vec![Some("name".into()), Some("n".into())],
            empty_as_null: true,
        })
        .await
        .unwrap();
    assert_eq!(imported, 2);
    assert_eq!(run(&s, "SELECT n FROM t WHERE name = 'multi\nline'").await.results[0].rows[0][0], Value::from(2.0));
    l.close().await;
    let _ = std::fs::remove_dir_all(lsdir);
    let _ = std::fs::remove_dir_all(ldir);
    s.close().await;
    sh(&srv, &format!("rm -rf {dir}")).await;
}

const FOREVER: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c";

#[tokio::test(flavor = "multi_thread")]
async fn stop_reconnect_and_paging() {
    let Some(srv) = server() else { return };
    let (s, dir) = fresh(&srv).await;
    let s = std::sync::Arc::new(s);
    run(&s, "CREATE TABLE k (x); BEGIN; INSERT INTO k VALUES (1);").await;
    let runner = {
        let s = s.clone();
        tokio::spawn(async move { s.execute(FOREVER.into(), None).await })
    };
    tokio::time::sleep(Duration::from_millis(800)).await;
    s.cancel().await.unwrap();
    let stopped = tokio::time::timeout(Duration::from_secs(10), runner).await.expect("Stop works").unwrap();
    let e = stopped.error.unwrap();
    assert!(e.starts_with("Query cancelled") && e.contains("rolled back"), "{e}");
    assert_eq!(
        run(&s, "SELECT count(*) FROM k").await.results[0].rows[0][0],
        Value::from(0),
        "the transaction rolled back"
    );
    assert_eq!(run(&s, "SELECT 1").await.error, None, "the console is usable");
    // Stop with nothing running changes nothing.
    run(&s, "CREATE TEMP TABLE tmp (x)").await;
    s.cancel().await.unwrap();
    assert_eq!(run(&s, "SELECT * FROM tmp").await.error, None);
    // Nor right after a result came back: the console is free by then.
    for i in 0..30 {
        run(&s, "SELECT 1").await;
        s.cancel().await.unwrap();
        assert_eq!(run(&s, "SELECT * FROM tmp").await.error, None, "Stop just after a query, try {i}");
    }

    // The process (or its connection) dies while idle: reported once, then reopened.
    sh(&srv, &format!("pkill -KILL -f '{dir}/t.db'")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let e = run(&s, "SELECT 1").await.error.unwrap();
    assert!(e.contains("will be reopened"), "{e}");
    assert_eq!(run(&s, "SELECT 2").await.results[0].rows[0][0], Value::from(2));
    assert_eq!(s.tables("main").await.unwrap().len(), 1, "the app's process came back too");

    // Past the row cap: the same paging as local consoles, every row in order.
    let n = 25_001;
    let r = run(&s, &format!("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < {n}) SELECT x, 'r' || x FROM c; SELECT 'after';")).await;
    assert_eq!(r.error, None);
    assert_eq!(r.results.len(), 1);
    let cursor = r.results[0].cursor.expect("paused");
    let mut all: Vec<i64> = r.results[0].rows.iter().map(|r| r[0].as_i64().unwrap()).collect();
    let last = loop {
        let p = s.fetch_rows(cursor, 9_000).await.unwrap();
        all.extend(p.rows.iter().map(|r| r[0].as_i64().unwrap()));
        if !p.more {
            break p;
        }
    };
    assert_eq!(all, (1..=n).collect::<Vec<_>>());
    assert_eq!(last.rest[0].rows[0][0], Value::from("after"));
    // Paused, then Stop: released, and the console is usable again.
    let r = run(
        &s,
        &format!("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < {n}) SELECT x FROM c"),
    )
    .await;
    assert!(r.results[0].cursor.is_some());
    s.cancel().await.unwrap();
    let r = run(&s, "SELECT 3").await;
    assert_eq!(r.error, None);
    assert_eq!(r.results[0].rows[0][0], Value::from(3));
    s.close().await;
    sh(&srv, &format!("rm -rf {dir}")).await;
}

/// Another sqlite3 on the server inserts `value` and holds the write lock `secs` seconds.
async fn hold_lock(srv: &Server, path: &str, value: i64, secs: u64) {
    let script = format!(
        "(echo \"BEGIN IMMEDIATE; INSERT INTO w VALUES ({value});\"; sleep {secs}; echo COMMIT\\;) | sqlite3 {path}"
    );
    sh(srv, &format!("setsid sh -c '{script}' >/dev/null 2>&1 < /dev/null &")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn busy_timeout_and_wal() {
    let Some(srv) = server() else { return };
    let (s, dir) = fresh(&srv).await;
    run(&s, "PRAGMA journal_mode = WAL; CREATE TABLE w (x);").await;
    let path = format!("{dir}/t.db");
    // Another process (the application) holds the write lock for 2 s: the write waits for it.
    hold_lock(&srv, &path, 1, 2).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = std::time::Instant::now();
    let r = run(&s, "INSERT INTO w VALUES (2)").await;
    assert_eq!(r.error, None);
    assert!(started.elapsed() > Duration::from_millis(1000), "it waited for the lock");
    // Reads see what the other process committed, and don't wait for its writes (WAL).
    assert_eq!(run(&s, "SELECT count(*) FROM w").await.results[0].rows[0][0], Value::from(2));
    hold_lock(&srv, &path, 3, 8).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(run(&s, "SELECT count(*) FROM w").await.results[0].rows[0][0], Value::from(2), "WAL: no wait to read");
    let e = run(&s, "INSERT INTO w VALUES (4)").await.error.unwrap();
    assert!(e.starts_with("database is locked") && e.contains("more than 5 s"), "{e}");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(s.fetch_table(page("w")).await.unwrap().total, Some(3), "the app's process sees the commit");
    let summary = test(&srv, &cfg(&srv, &format!("~/{path}"))).await.unwrap();
    assert!(summary.contains("WAL"), "{summary}");
    s.close().await;
    sh(&srv, &format!("rm -rf {dir}")).await;
}

/// Query parameters: the sqlite3 shell has no bind API, so the values are written in as
/// literals, with the quoting of the data editor. They read back exactly.
#[tokio::test(flavor = "multi_thread")]
async fn query_parameters_inlined() {
    use super::params::{BoundStatement, tests::bound};
    let Some(srv) = server() else { return };
    let (s, dir) = fresh(&srv).await;
    run(&s, "CREATE TABLE t (id INTEGER PRIMARY KEY, label TEXT, n)").await;
    let exec = |b: Vec<BoundStatement>| {
        tokio::time::timeout(Duration::from_secs(60), s.execute_with(String::new(), Some(b), None))
    };
    let awkward = "it's -- \"x\"; ; \r\n\\ end";
    let r = exec(vec![
        bound(&["INSERT INTO t (label, n) VALUES (", ", ", ") -- trailing comment"], &[Some(awkward), Some("7")]),
        bound(&["INSERT INTO t (label, n) VALUES (", ", ", ")"], &[None, None]),
        bound(&["SELECT label, n, typeof(n) FROM t WHERE id = ", ""], &[Some("1")]),
        bound(&["SELECT count(*) FROM t WHERE label IS ", ""], &[None]),
    ])
    .await
    .expect("no hang");
    assert_eq!(r.error, None);
    assert_eq!(r.results.len(), 4);
    assert_eq!(r.results[2].rows[0], vec![Value::from(awkward), Value::from(7), Value::from("integer")]);
    assert_eq!(r.results[3].rows[0][0], Value::from(1));
    // A TEXT column stores exactly what was typed, as locally.
    let r = exec(vec![
        bound(&["INSERT INTO t (label) VALUES (", "), (", "), (", ")"], &[Some("1.10"), Some("1e3"), Some("1.5")]),
        BoundStatement::plain("SELECT label, typeof(label) FROM t WHERE id > 2 ORDER BY id"),
    ])
    .await
    .expect("no hang");
    assert_eq!(r.error, None);
    let texts: Vec<_> = r.results[1].rows.iter().map(|row| (row[0].clone(), row[1].clone())).collect();
    assert_eq!(
        texts,
        ["1.10", "1e3", "1.5"].map(|v| (Value::from(v), Value::from("text"))).to_vec(),
        "values written back as typed"
    );
    let plan = s
        .explain_with(String::new(), Some(bound(&["SELECT * FROM t WHERE id = ", ""], &[Some("1")])), None, false)
        .await
        .unwrap();
    assert!(plan.query.ends_with("WHERE id = 1"), "{}", plan.query);
    s.close().await;
    sh(&srv, &format!("rm -rf {dir}")).await;
}
