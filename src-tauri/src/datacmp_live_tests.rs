//! Data compare against real servers, skipped unless their variables name them (see
//! docs/development.md): `RUSTGRIP_TEST_PG`, `RUSTGRIP_TEST_MYSQL` / `RUSTGRIP_TEST_MARIADB`,
//! `RUSTGRIP_TEST_SQLITE_SSH`. Postgres: the schemas `rustgrip_dcmp_a` and `rustgrip_dcmp_b`;
//! MySQL and MariaDB: the databases of those names; SQLite over SSH: a folder `~/rgtest/<uuid>`.
//! Each test compares two tables with every kind of difference, runs the sync script, compares
//! again (no difference left), then does it again with "Apply".

use super::*;

/// The Postgres tests here share the schemas rustgrip_dcmp_a and rustgrip_dcmp_b: one at a time.
static PG_SCHEMAS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn exec(s: &Session, sql: &str) {
    let r = s.execute(sql.into(), None).await;
    assert_eq!(r.error, None, "{sql}");
}

fn req(job: u64, ns: (&str, &str), key: &[&str]) -> CompareRequest {
    CompareRequest {
        job,
        source: TableRef { namespace: ns.0.into(), table: "t".into() },
        target: TableRef { namespace: ns.1.into(), table: "t".into() },
        key: key.iter().map(|k| k.to_string()).collect(),
        exclude: vec!["updated_at".into()],
        cap: None,
    }
}

const ALL: ScriptOptions = ScriptOptions { insert: true, update: true, delete: true };

/// The target is a copy of the source, then `damage` runs on it. Expected counts: 2 identical,
/// 3 different, 1 only in source, 1 only in target. Then sync by running the script's text,
/// compare again, damage again, sync with `apply`, compare again.
async fn round_trip(
    label: &str,
    src: Arc<Session>,
    tgt: Arc<Session>,
    ns: (&str, &str),
    key: &[&str],
    damage: &str,
    expect_changed: &[&[&str]],
) {
    let job = 7_000 + label.len() as u64 * 10;
    exec(&tgt, damage).await;
    let r =
        compare("s", src.clone(), "t", tgt.clone(), req(job, ns, key)).await.unwrap_or_else(|e| panic!("{label}: {e}"));
    assert_eq!(r.counts, Counts { identical: 2, different: 3, only_source: 1, only_target: 1 }, "{label}: {r:#?}");
    let names: Vec<&str> = r.key.iter().chain(&r.columns).map(String::as_str).collect();
    let changed: Vec<Vec<&str>> = r.different.iter().map(|d| d.changed.iter().map(|&i| names[i]).collect()).collect();
    assert_eq!(changed, expect_changed, "{label}: the differing columns of B, Z and é");
    let s = script(&[job], ALL, &[format!("{label} sync")]).unwrap();
    assert_eq!(s.statements, 5, "{label}: {}", s.sql);
    let run = tgt.execute(s.sql.clone(), None).await;
    assert_eq!(run.error, None, "{label}: the script runs as it is:\n{}", s.sql);
    let again = compare("s", src.clone(), "t", tgt.clone(), req(job + 1, ns, key)).await.unwrap();
    assert_eq!(
        again.counts,
        Counts { identical: 6, different: 0, only_source: 0, only_target: 0 },
        "{label} after the script: {again:#?}\n{}",
        s.sql
    );

    exec(&tgt, damage).await;
    let r = compare("s", src.clone(), "t", tgt.clone(), req(job + 2, ns, key)).await.unwrap();
    assert_eq!(r.counts.different + r.counts.only_source + r.counts.only_target, 5, "{label}");
    assert_eq!(apply("t", &tgt, &[job + 2], ALL).await.unwrap_or_else(|e| panic!("{label}: {e}")), 5);
    let again = compare("s", src.clone(), "t", tgt.clone(), req(job + 3, ns, key)).await.unwrap();
    assert_eq!(
        again.counts,
        Counts { identical: 6, different: 0, only_source: 0, only_target: 0 },
        "{label} after apply"
    );
    release(&[job, job + 1, job + 2, job + 3]);
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_round_trip() {
    let _one_at_a_time = PG_SCHEMAS.lock().await;
    let (Some(a), Some(b)) = (super::super::pg_live_tests::open().await, super::super::pg_live_tests::open().await)
    else {
        return;
    };
    let (a, b) = (Arc::new(a), Arc::new(b));
    let table = |s: &str| {
        format!(
            "DROP SCHEMA IF EXISTS {s} CASCADE; CREATE SCHEMA {s};
             CREATE TABLE {s}.t (code text NOT NULL, n int NOT NULL, big bigint, dec numeric(30,10), r real,
               d double precision, txt text, raw bytea, flag boolean, day date, at timestamp(6), atz timestamptz,
               j json, jb jsonb, u uuid, ip inet, arr int[], tags varchar(20)[], tm time[], updated_at timestamptz DEFAULT now(),
               total bigint GENERATED ALWAYS AS (n * 2) STORED, PRIMARY KEY (code, n));"
        )
    };
    exec(&a, &table("rustgrip_dcmp_a")).await;
    exec(&a, &table("rustgrip_dcmp_b")).await;
    exec(
        &a,
        r#"INSERT INTO rustgrip_dcmp_a.t (code, n, big, dec, r, d, txt, raw, flag, day, at, atz, j, jb, u, ip, arr, tags, tm) VALUES
          ('a', 1, 9007199254740993, 12345678901234567890.0123456789, 1.1, 0.1, E'it''s "q"\nline ✓ é \\ back', '\x00ff', true,
           '2024-02-29', '2024-01-01 10:00:00.123456', '2024-01-01 10:00:00+02', '{"a":1,"b":[1,2]}', '{"z":1,"a":2}',
           'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '10.0.0.1', '{1,2,NULL}', '{x,"y z",NULL}', '{10:00:00.5}'),
          ('aa', 1, -9007199254740993, -0.5, -3.25, 1e300, 'plain', '', false, '1999-12-31', '1999-12-31 23:59:59', '1999-12-31 23:59:59Z',
           '[]', 'null', NULL, '::1', '{}', '{}', '{}'),
          ('B', 1, 1, 12345678901234567890.0123456789, NULL, NULL, 'B', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
          ('é', 2, 2, 2.5, 2.5, 2.5, 'accent', '\x01', true, '2000-01-01', '2000-01-01 00:00:00', '2000-01-01 00:00:00Z', '{"k":"v"}', '{"k":"v"}', NULL, NULL, NULL, '{é}', '{23:59:59}'),
          ('z', 3, 3, 3, 3, 3, 'only in source', '\x02', false, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, '{z}', NULL),
          ('Z', 4, 4, 4, 4, 4, '', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);"#,
    )
    .await;
    let damage = "TRUNCATE rustgrip_dcmp_b.t;
        INSERT INTO rustgrip_dcmp_b.t SELECT code, n, big, dec, r, d, txt, raw, flag, day, at, atz, j, jb, u, ip, arr, tags, tm, updated_at FROM rustgrip_dcmp_a.t;
        UPDATE rustgrip_dcmp_b.t SET updated_at = updated_at + interval '1 day';
        UPDATE rustgrip_dcmp_b.t SET jb = '{\"a\":2,\"z\":1}' WHERE code = 'a';
        UPDATE rustgrip_dcmp_b.t SET dec = 12345678901234567890.0123456790 WHERE code = 'B';
        UPDATE rustgrip_dcmp_b.t SET big = big - 1, txt = 'old', raw = '\\x0102', j = '{\"k\":\"w\"}', atz = atz + interval '1 microsecond',
          tags = '{e}', tm = '{23:59:58}' WHERE code = 'é';
        UPDATE rustgrip_dcmp_b.t SET txt = NULL WHERE code = 'Z';
        DELETE FROM rustgrip_dcmp_b.t WHERE code = 'z';
        INSERT INTO rustgrip_dcmp_b.t (code, n, txt) VALUES ('m', 9, 'only in target');";
    // Two connections, and one connection with both schemas.
    let changed: &[&[&str]] = &[&["dec"], &["txt"], &["big", "txt", "raw", "atz", "j", "tags", "tm"]];
    let ns = ("rustgrip_dcmp_a", "rustgrip_dcmp_b");
    round_trip("postgres", a.clone(), b.clone(), ns, &["code", "n"], damage, changed).await;
    round_trip("postgres-one-connection", a.clone(), a.clone(), ns, &["code", "n"], damage, changed).await;
    exec(&a, "DROP SCHEMA rustgrip_dcmp_a CASCADE; DROP SCHEMA rustgrip_dcmp_b CASCADE;").await;
}

/// Numeric keys and values `Decimal` can't hold: infinities, NaN, 30 digits (Postgres 14+).
#[tokio::test(flavor = "multi_thread")]
async fn postgres_numeric_beyond_decimal() {
    let _one_at_a_time = PG_SCHEMAS.lock().await;
    let Some(a) = super::super::pg_live_tests::open().await else { return };
    let a = Arc::new(a);
    let long = "123456789012345678901234567890";
    exec(
        &a,
        &format!(
            "DROP SCHEMA IF EXISTS rustgrip_dcmp_a CASCADE; CREATE SCHEMA rustgrip_dcmp_a;
             DROP SCHEMA IF EXISTS rustgrip_dcmp_b CASCADE; CREATE SCHEMA rustgrip_dcmp_b;
             CREATE TABLE rustgrip_dcmp_a.t (k numeric PRIMARY KEY, v numeric);
             INSERT INTO rustgrip_dcmp_a.t VALUES ('-Infinity', 1), ('NaN', 2), (-1, 3), ({long}, {long}),
               ({long}.5, 'Infinity'), ('Infinity', 'NaN');
             CREATE TABLE rustgrip_dcmp_b.t AS SELECT * FROM rustgrip_dcmp_a.t;
             ALTER TABLE rustgrip_dcmp_b.t ADD PRIMARY KEY (k);
             UPDATE rustgrip_dcmp_b.t SET v = {long}1 WHERE k = {long};"
        ),
    )
    .await;
    let mut r = req(7_800, ("rustgrip_dcmp_a", "rustgrip_dcmp_b"), &["k"]);
    r.exclude = vec![];
    let got = compare("s", a.clone(), "s", a.clone(), r).await.unwrap();
    assert_eq!(got.counts, Counts { identical: 5, different: 1, only_source: 0, only_target: 0 });
    assert_eq!(apply("s", &a, &[7_800], ALL).await.unwrap(), 1);
    let mut r = req(7_801, ("rustgrip_dcmp_a", "rustgrip_dcmp_b"), &["k"]);
    r.exclude = vec![];
    let got = compare("s", a.clone(), "s", a.clone(), r).await.unwrap();
    assert_eq!(got.counts.identical, 6);
    release(&[7_800, 7_801]);
    exec(&a, "DROP SCHEMA rustgrip_dcmp_a CASCADE; DROP SCHEMA rustgrip_dcmp_b CASCADE;").await;
}

/// Serial and identity columns: after the sync, the target's sequences are past the copied keys.
#[tokio::test(flavor = "multi_thread")]
async fn postgres_sequences_after_sync() {
    let _one_at_a_time = PG_SCHEMAS.lock().await;
    let Some(a) = super::super::pg_live_tests::open().await else { return };
    let a = Arc::new(a);
    let ddl = |s: &str| {
        format!(
            "DROP SCHEMA IF EXISTS {s} CASCADE; CREATE SCHEMA {s};
             CREATE TABLE {s}.t (id serial PRIMARY KEY, n int GENERATED ALWAYS AS IDENTITY, v text);
             CREATE TABLE {s}.e (id bigserial PRIMARY KEY, v text);"
        )
    };
    exec(&a, &ddl("rustgrip_dcmp_a")).await;
    exec(&a, &ddl("rustgrip_dcmp_b")).await;
    exec(
        &a,
        "INSERT INTO rustgrip_dcmp_a.t (v) SELECT 'v' || x FROM generate_series(1, 5) x;
         INSERT INTO rustgrip_dcmp_b.t (v) VALUES ('v1');",
    )
    .await;
    let ns = ("rustgrip_dcmp_a", "rustgrip_dcmp_b");
    let mut r = req(7_850, ns, &["id"]);
    r.exclude = vec![];
    compare("s", a.clone(), "s", a.clone(), r).await.unwrap();
    // An empty table on both sides: nothing written to it, its sequence isn't moved.
    let mut e = req(7_851, ns, &["id"]);
    e.source.table = "e".into();
    e.target.table = "e".into();
    e.exclude = vec![];
    compare("s", a.clone(), "s", a.clone(), e).await.unwrap();
    let s = script(&[7_850, 7_851], ALL, &[]).unwrap();
    assert!(s.sql.contains("-- SEQUENCES t: 2") && !s.sql.contains("-- SEQUENCES e"), "{}", s.sql);
    assert_eq!(apply("s", &a, &[7_850, 7_851], ALL).await.unwrap(), 4);
    // New rows of the application get the next keys, not the copied ones.
    exec(&a, "INSERT INTO rustgrip_dcmp_b.t (v) VALUES ('new');").await;
    let got = a.execute("SELECT id, n FROM rustgrip_dcmp_b.t WHERE v = 'new'".into(), None).await;
    assert_eq!(got.results[0].rows[0], vec![Value::from(6), Value::from(6)]);
    // The script's text too, with an empty target table.
    exec(&a, "TRUNCATE rustgrip_dcmp_b.t RESTART IDENTITY;").await;
    let mut r = req(7_852, ns, &["id"]);
    r.exclude = vec![];
    compare("s", a.clone(), "s", a.clone(), r).await.unwrap();
    exec(&a, &script(&[7_852], ALL, &[]).unwrap().sql).await;
    exec(&a, "INSERT INTO rustgrip_dcmp_b.t (v) VALUES ('new');").await;
    let got = a.execute("SELECT id FROM rustgrip_dcmp_b.t WHERE v = 'new'".into(), None).await;
    assert_eq!(got.results[0].rows[0][0], Value::from(6));
    release(&[7_850, 7_851, 7_852]);
    exec(&a, "DROP SCHEMA rustgrip_dcmp_a CASCADE; DROP SCHEMA rustgrip_dcmp_b CASCADE;").await;
}

/// Keys of different kinds: Postgres `date` and `uuid` against SQLite TEXT, both ways.
#[tokio::test(flavor = "multi_thread")]
async fn postgres_date_and_uuid_keys_against_sqlite_text() {
    let _one_at_a_time = PG_SCHEMAS.lock().await;
    let Some(pg) = super::super::pg_live_tests::open().await else { return };
    let pg = Arc::new(pg);
    let dir = std::env::temp_dir().join(format!("rustgrip-dcmp-live-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = super::super::tests::sqlite_cfg(&dir.join("b.db"));
    cfg.id = uuid::Uuid::new_v4().to_string();
    let lite = Arc::new(Session::open(&cfg, None, None).await.unwrap());
    exec(
        &pg,
        "DROP SCHEMA IF EXISTS rustgrip_dcmp_a CASCADE; CREATE SCHEMA rustgrip_dcmp_a;
         CREATE TABLE rustgrip_dcmp_a.t (id date PRIMARY KEY, u uuid UNIQUE NOT NULL, v text);
         INSERT INTO rustgrip_dcmp_a.t VALUES ('2024-01-01', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'a'),
           ('2024-01-02', 'b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'b'), ('2024-02-01', 'c0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'c');",
    )
    .await;
    exec(
        &lite,
        "CREATE TABLE t (id TEXT PRIMARY KEY, u TEXT NOT NULL UNIQUE, v TEXT);
         INSERT INTO t VALUES ('2024-01-01', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'a'),
           ('2024-01-02', 'b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'old'), ('2024-03-01', 'd0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'd');",
    )
    .await;
    for (job, key) in [(7_870, "id"), (7_872, "u")] {
        let mut r = req(job, ("rustgrip_dcmp_a", "main"), &[key]);
        r.exclude = vec![];
        let got = compare("p", pg.clone(), "l", lite.clone(), r).await.unwrap();
        assert_eq!(got.counts, Counts { identical: 1, different: 1, only_source: 1, only_target: 1 }, "{key}");
        // And SQLite as the source.
        let mut r = req(job + 1, ("main", "rustgrip_dcmp_a"), &[key]);
        r.exclude = vec![];
        let got = compare("l", lite.clone(), "p", pg.clone(), r).await.unwrap();
        assert_eq!(got.counts, Counts { identical: 1, different: 1, only_source: 1, only_target: 1 }, "{key} reversed");
    }
    assert_eq!(apply("l", &lite, &[7_870], ALL).await.unwrap(), 3);
    let mut r = req(7_874, ("rustgrip_dcmp_a", "main"), &["id"]);
    r.exclude = vec![];
    let got = compare("p", pg.clone(), "l", lite.clone(), r).await.unwrap();
    assert_eq!(got.counts, Counts { identical: 3, different: 0, only_source: 0, only_target: 0 });
    release(&[7_870, 7_871, 7_872, 7_873, 7_874]);
    lite.close().await;
    exec(&pg, "DROP SCHEMA rustgrip_dcmp_a CASCADE;").await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql_and_mariadb_round_trip() {
    for (label, s) in super::super::my_live_tests::servers().await {
        let s = Arc::new(s);
        let table = |db: &str| {
            format!(
                "DROP DATABASE IF EXISTS {db}; CREATE DATABASE {db} CHARACTER SET utf8mb4;
                 CREATE TABLE {db}.t (code varchar(20) NOT NULL, n int NOT NULL, big bigint unsigned, dec_ decimal(30,10),
                   f float, d double, txt text, raw blob, flag tinyint(1), day date, at datetime(6), ts timestamp(6) NULL,
                   j json, e enum('x','y'), updated_at datetime, total int AS (n * 2) STORED, PRIMARY KEY (code, n));"
            )
        };
        exec(&s, &table("rustgrip_dcmp_a")).await;
        exec(&s, &table("rustgrip_dcmp_b")).await;
        exec(
            &s,
            r#"INSERT INTO rustgrip_dcmp_a.t (code, n, big, dec_, f, d, txt, raw, flag, day, at, ts, j, e, updated_at) VALUES
              ('a', 1, 18446744073709551615, 12345678901234567890.0123456789, 1.1, 0.1, 'it''s "q"\nline ✓ é \\ back', X'00FF', 1,
               '2024-02-29', '2024-01-01 10:00:00.123456', '2024-01-01 10:00:00.5', '{"a":1,"b":[1,2]}', 'x', NOW()),
              ('aa', 1, 9007199254740993, -0.5, -3.25, 1e300, 'plain', X'', 0, '1999-12-31', '1999-12-31 23:59:59', NULL, '[]', 'y', NOW()),
              ('B', 1, 1, 12345678901234567890.0123456789, NULL, NULL, 'B', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NOW()),
              ('é', 2, 2, 2.5, 2.5, 2.5, 'accent', X'01', 1, '2000-01-01', '2000-01-01 00:00:00', '2000-01-01 00:00:00', '{"k":"v"}', 'x', NOW()),
              ('z', 3, 3, 3, 3, 3, 'only in source', X'02', 0, NULL, NULL, NULL, NULL, NULL, NOW()),
              ('Z', 4, 4, 4, 4, 4, '', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NOW());"#,
        )
        .await;
        let damage = "DELETE FROM rustgrip_dcmp_b.t;
            INSERT INTO rustgrip_dcmp_b.t (code, n, big, dec_, f, d, txt, raw, flag, day, at, ts, j, e, updated_at)
              SELECT code, n, big, dec_, f, d, txt, raw, flag, day, at, ts, j, e, updated_at FROM rustgrip_dcmp_a.t;
            UPDATE rustgrip_dcmp_b.t SET updated_at = updated_at + INTERVAL 1 DAY;
            UPDATE rustgrip_dcmp_b.t SET j = '{\"b\": [1, 2], \"a\": 1}' WHERE code = 'a';
            UPDATE rustgrip_dcmp_b.t SET dec_ = 12345678901234567890.0123456790 WHERE code = 'B';
            UPDATE rustgrip_dcmp_b.t SET big = big - 1, txt = 'old', raw = X'0102', j = '{\"k\":\"w\"}', at = '2000-01-01 00:00:00.000001' WHERE code = 'é';
            UPDATE rustgrip_dcmp_b.t SET txt = NULL WHERE code = 'Z' AND n = 4;
            DELETE FROM rustgrip_dcmp_b.t WHERE code = 'z' AND n = 3;
            INSERT INTO rustgrip_dcmp_b.t (code, n, txt) VALUES ('m', 9, 'only in target');";
        let changed: &[&[&str]] = &[&["dec_"], &["txt"], &["big", "txt", "raw", "at", "j"]];
        round_trip(
            label,
            s.clone(),
            s.clone(),
            ("rustgrip_dcmp_a", "rustgrip_dcmp_b"),
            &["code", "n"],
            damage,
            changed,
        )
        .await;
        exec(&s, "DROP DATABASE rustgrip_dcmp_a; DROP DATABASE rustgrip_dcmp_b;").await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_over_ssh_round_trip() {
    use crate::config::{Secrets, SqliteSsh, SshAuth, SshConfig};
    let Ok(addr) = std::env::var("RUSTGRIP_TEST_SQLITE_SSH") else { return };
    let (host, port) = addr.rsplit_once(':').unwrap_or((&addr, "22"));
    let ssh = SshConfig {
        host: host.into(),
        port: port.parse().unwrap(),
        user: std::env::var("RUSTGRIP_TEST_SQLITE_SSH_USER").unwrap_or_else(|_| "rg".into()),
        auth: SshAuth::Password,
        jump: None,
    };
    let secrets = Secrets { ssh_secret: std::env::var("RUSTGRIP_TEST_SQLITE_SSH_PASSWORD").ok(), ..Default::default() };
    let dir = format!("rgtest/{}", uuid::Uuid::new_v4().simple());
    let open = |file: &str| {
        let mut c = super::super::tests::sqlite_cfg(std::path::Path::new(file));
        c.file_path = Some(format!("~/{dir}/{file}"));
        c.ssh = Some(ssh.clone());
        c.sqlite_ssh = Some(SqliteSsh { binary: None, create: true });
        let secrets = secrets.clone();
        async move {
            let opened =
                sqlite_ssh::Remote::open(&c, &secrets, crate::tunnel::HostKeys::default(), false).await.unwrap();
            Arc::new(Session::from_remote(opened.remote.unwrap()))
        }
    };
    // The folder: created through a first connection's shell.
    let (s, _) = crate::tunnel::connect(&ssh, &secrets, crate::tunnel::HostKeys::default()).await.unwrap();
    let mut ch = s.handle.channel_open_session().await.unwrap();
    ch.exec(true, format!("mkdir -p {dir}")).await.unwrap();
    while let Some(m) = ch.wait().await {
        if matches!(m, russh::ChannelMsg::Close | russh::ChannelMsg::Eof | russh::ChannelMsg::ExitStatus { .. }) {
            break;
        }
    }
    let (a, b) = (open("a.db").await, open("b.db").await);
    let ddl = "CREATE TABLE t (code TEXT NOT NULL, n INTEGER NOT NULL, big INTEGER, r REAL, txt TEXT, raw BLOB, \
               updated_at TEXT, PRIMARY KEY (code, n));";
    exec(&a, ddl).await;
    exec(&b, ddl).await;
    let rows = "INSERT INTO t VALUES
        ('a', 1, 9007199254740993, 0.1, 'it''s \"q\"' || char(10) || 'line ✓ é' || char(13), x'00ff', 'x'),
        ('aa', 1, -9007199254740993, 1e300, 'plain', x'', 'x'),
        ('B', 1, 1, NULL, 'B', NULL, 'x'),
        ('é', 2, 2, 2.5, 'accent', x'01', 'x'),
        ('z', 3, 3, 3, 'only in source', x'02', 'x'),
        ('Z', 4, 4, 4, '', NULL, 'x');";
    exec(&a, rows).await;
    let damage = format!(
        "DELETE FROM t; {}
         UPDATE t SET updated_at = 'y';
         UPDATE t SET big = 9007199254740992 WHERE code = 'B';
         UPDATE t SET txt = 'old', raw = x'0102', r = 2.5000001 WHERE code = 'é';
         UPDATE t SET txt = NULL WHERE code = 'Z';
         UPDATE t SET r = 0.1 WHERE code = 'a';
         DELETE FROM t WHERE code = 'z';
         INSERT INTO t (code, n, txt) VALUES ('m', 9, 'only in target');",
        rows
    );
    // "a" (the same 0.1 written again) and "aa" stay identical: 3 different (B, Z, é).
    let changed: &[&[&str]] = &[&["big"], &["txt"], &["r", "txt", "raw"]];
    round_trip("sqlite-ssh", a.clone(), b.clone(), ("main", "main"), &["code", "n"], &damage, changed).await;
    // Both sides through the same remote process (two tables of one file).
    exec(&a, "CREATE TABLE u AS SELECT * FROM t; UPDATE u SET txt = 'changed' WHERE code = 'a';").await;
    let mut r = req(7_900, ("main", "main"), &["code", "n"]);
    r.target.table = "u".into();
    let got = compare("s", a.clone(), "s", a.clone(), r).await.unwrap();
    assert_eq!(got.counts, Counts { identical: 5, different: 1, only_source: 0, only_target: 0 });
    release(&[7_900]);
    a.close().await;
    b.close().await;
    let ch = s.handle.channel_open_session().await.unwrap();
    ch.exec(true, format!("rm -r -- {dir}")).await.unwrap();
}
