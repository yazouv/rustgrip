//! Data compare: value rules, the merge, the script, and a SQLite round trip.

use super::*;

fn dec(s: &str) -> V {
    V::Dec(Decimal::from_str_exact(s).unwrap())
}

#[test]
fn values_compare_by_meaning() {
    // Numbers across types.
    assert!(same(&V::Int(1), &dec("1.00")));
    assert!(same(&V::Int(1), &V::F64(1.0)));
    assert!(same(&dec("0.1"), &V::F64(0.1)));
    assert!(!same(&dec("0.1"), &dec("0.10000001")));
    assert!(same(&V::F32(1.1), &V::F64(1.1)), "compared at single precision");
    assert!(!same(&V::F64(1.1), &V::F64(1.1000000001)));
    assert!(same(&V::F64(f64::NAN), &V::F64(f64::NAN)));
    assert!(same(&V::Bool(true), &V::Int(1)));
    let big = (1i128 << 53) + 1;
    assert!(!same(&V::Int(big), &V::Int(big - 1)), "big integers stay exact");
    assert!(same(&V::Int(big), &V::Text(big.to_string())));
    // NULL is not empty.
    assert!(same(&V::Null, &V::Null));
    assert!(!same(&V::Null, &V::Text(String::new())));
    assert!(!same(&V::Text("a".into()), &V::Text("a ".into())));
    // Text and blobs.
    assert!(same(&V::Text("hé".into()), &V::Bytes("hé".as_bytes().to_vec())));
    assert!(!same(&V::Bytes(vec![0, 1]), &V::Bytes(vec![0, 2])));
    // Dates and times: zone or not, text.
    let ts = NaiveDate::from_ymd_opt(2024, 5, 1).unwrap().and_hms_micro_opt(10, 0, 0, 500).unwrap();
    assert!(same(&V::Ts(ts), &V::TsTz(ts.and_utc())));
    assert!(same(&V::TsTz(ts.and_utc()), &V::Text("2024-05-01 12:00:00.0005+02:00".into())));
    assert!(same(&V::Ts(ts), &V::Text("2024-05-01 10:00:00.000500".into())));
    assert!(!same(&V::Ts(ts), &V::Text("2024-05-01 10:00:00".into())));
    assert!(same(&V::Date(ts.date()), &V::Text("2024-05-01".into())));
    // JSON as documents.
    let j = |s: &str| V::Json(serde_json::from_str(s).unwrap());
    assert!(same(&j(r#"{"a":1,"b":[1,2]}"#), &j(r#"{"b":[1,2],"a":1}"#)));
    assert!(same(&j(r#"{"a":1.0}"#), &V::Text(r#"{ "a": 1 }"#.into())));
    assert!(!same(&j(r#"{"a":1}"#), &j(r#"{"a":"1"}"#)));
    // UUIDs and their text.
    let u = uuid::Uuid::parse_str("6f9619ff-8b86-d011-b42d-00c04fc964ff").unwrap();
    assert!(same(&V::Uuid(u), &V::Text("6F9619FF-8B86-D011-B42D-00C04FC964FF".into())));
}

#[test]
fn keys_sort_like_the_databases_read_them() {
    use std::cmp::Ordering::*;
    assert_eq!(cmp_key(&V::Null, &V::Int(0)), Less);
    assert_eq!(cmp_key(&V::Int(2), &dec("10")), Less);
    assert_eq!(cmp_key(&V::Int(10), &V::Text("1".into())), Less, "numbers before text, as SQLite");
    assert_eq!(cmp_key(&V::Text("B".into()), &V::Text("a".into())), Less, "bytes, not a locale");
    assert_eq!(cmp_key(&V::Text("z".into()), &V::Text("é".into())), Less);
    assert_eq!(cmp_key(&V::Text("x".into()), &V::Bytes(vec![0])), Less);
    assert_eq!(cmp_key(&V::Int(i64::MAX as i128 + 1), &V::Int(i64::MAX as i128)), Greater);
    assert_eq!(cmp_keys(&[V::Int(1), V::Text("b".into())], &[V::Int(1), V::Text("a".into())]), Greater);
}

#[test]
fn numerics_beyond_decimal_stay_exact_and_in_postgres_order() {
    use std::cmp::Ordering::*;
    let n = |s: &str| fix(V::Text(s.into()), Hint::Numeric);
    let a = "123456789012345678901234567890";
    let b = "123456789012345678901234567891";
    assert_eq!(n(a), V::Big(a.into()));
    assert!(!same(&n(a), &n(b)), "30 digits, the last one differs");
    assert!(same(&n(a), &n(&format!("{a}.000"))));
    assert!(same(&n(a), &V::Text(a.into())), "and the same digits as text");
    assert!(same(&n("12.50"), &dec("12.5")));
    assert_eq!(n("-Infinity"), V::F64(f64::NEG_INFINITY));
    assert!(same(&n("NaN"), &n("NaN")));
    assert!(!same(&n("Infinity"), &n(a)));
    // Postgres' order: -Infinity, numbers, Infinity, NaN.
    let keys = [
        n("-Infinity"),
        n(&format!("-{b}")),
        n(&format!("-{a}")),
        V::Int(-1),
        dec("0.5"),
        n("0.50000000000000000000000000000001"),
        V::Int(1),
        n(a),
        n(&format!("{a}.5")),
        n(b),
        V::F64(1e300),
        n("Infinity"),
        n("NaN"),
    ];
    for w in keys.windows(2) {
        assert_eq!(cmp_key(&w[0], &w[1]), Less, "{:?} < {:?}", w[0], w[1]);
        assert_eq!(cmp_key(&w[1], &w[0]), Greater, "{:?} > {:?}", w[1], w[0]);
    }
    assert_eq!(cmp_key(&n(a), &n(&format!("{a}.0"))), Equal);
    assert_eq!(literal(&n(a), Dialect::MySql, "decimal"), a);
    assert_eq!(literal(&n("-Infinity"), Dialect::Postgres, "numeric"), "'-Infinity'");
    assert_eq!(display(&n("Infinity")), Value::from("Infinity"));
    assert_eq!(display(&n(b)), Value::from(b));
}

#[tokio::test]
async fn merge_takes_infinite_and_long_numeric_keys() {
    let (_tx, cancel) = watch::channel(false);
    let n = |s: &str| vec![fix(V::Text(s.into()), Hint::Numeric), V::Text("x".into())];
    let long = "123456789012345678901234567890";
    let rows = vec![n("-Infinity"), n("-1"), n(long), n("Infinity"), n("NaN")];
    let mut a = reader(rows.clone(), 1, cancel.clone());
    let mut target = rows;
    target[2] = n(&format!("{long}1"));
    let mut b = reader(target, 1, cancel);
    let counts = merge(&mut a, &mut b, 1..2, |_| Ok(())).await.unwrap();
    assert_eq!(counts, Counts { identical: 4, different: 0, only_source: 1, only_target: 1 });
}

#[test]
fn literals_per_dialect() {
    use Dialect::*;
    let t = V::Text("it's a \\ path\nline 2 ✓".into());
    assert_eq!(literal(&t, Postgres, "text"), "'it''s a \\ path\nline 2 ✓'");
    assert_eq!(literal(&t, MySql, "text"), "'it''s a \\\\ path\nline 2 ✓'");
    assert_eq!(literal(&t, Sqlite, "text"), "'it''s a \\ path\nline 2 ✓'");
    assert_eq!(literal(&V::Text("a\rb".into()), Sqlite, "text"), "('a' || char(13) || 'b')");
    assert_eq!(literal(&V::Bytes(vec![0, 255]), Postgres, "bytea"), "'\\x00FF'::bytea");
    assert_eq!(literal(&V::Bytes(vec![0, 255]), MySql, "blob"), "X'00FF'");
    assert_eq!(literal(&V::Text("ab".into()), Sqlite, "blob"), "X'6162'");
    assert_eq!(literal(&V::Int(9007199254740993), MySql, "bigint"), "9007199254740993");
    assert_eq!(literal(&V::Int(1), Postgres, "boolean"), "TRUE");
    assert_eq!(literal(&V::Bool(true), Sqlite, "boolean"), "1");
    assert_eq!(literal(&dec("12345678901234567.0100"), MySql, "decimal"), "12345678901234567.0100");
    assert_eq!(literal(&V::F64(0.1), Postgres, "double precision"), "0.1");
    assert_eq!(literal(&V::F64(1e300), MySql, "double"), "1e300");
    assert_eq!(literal(&V::F32(1.1), MySql, "float"), "1.1");
    assert_eq!(literal(&V::F64(f64::NAN), Postgres, "double precision"), "'NaN'");
    assert_eq!(literal(&V::F64(f64::NEG_INFINITY), Postgres, "real"), "'-Infinity'");
    let ts = NaiveDate::from_ymd_opt(2024, 5, 1).unwrap().and_hms_opt(10, 0, 0).unwrap();
    assert_eq!(literal(&V::TsTz(ts.and_utc()), Postgres, "timestamp with time zone"), "'2024-05-01T10:00:00+00:00'");
    assert_eq!(literal(&V::TsTz(ts.and_utc()), MySql, "timestamp"), "'2024-05-01 10:00:00'");
    assert_eq!(literal(&V::Null, MySql, "int"), "NULL");
    // Arrays, read as text, are written as text: Postgres casts it to the column's type.
    assert_eq!(literal(&V::Text("{a,\"b c\"}".into()), Postgres, "character varying(20)[]"), "'{a,\"b c\"}'");
    assert_eq!(literal(&V::Text("{\"\\\\x01\"}".into()), Postgres, "bytea[]"), "'{\"\\\\x01\"}'");
}

#[test]
fn selects_read_keys_in_byte_order() {
    let t = TableRef { namespace: "app".into(), table: "t".into() };
    let names = ["code".to_string(), "n".into(), "addr".into()];
    let (pg, hints) = Plan::select(
        Dialect::Postgres,
        &t,
        &names,
        &["character varying(10)".into(), "numeric(10,2)".into(), "inet".into()],
        2,
    );
    assert_eq!(
        pg,
        r#"SELECT "code", "n"::text, "addr"::text FROM "app"."t" ORDER BY "code" COLLATE "C" NULLS FIRST, "app"."t"."n" NULLS FIRST"#
    );
    assert_eq!(hints, [Hint::Plain, Hint::Numeric, Hint::Plain]);
    // Arrays: read and ordered as their text, whatever their element type.
    let arrays = ["tags".to_string(), "at".into(), "n".into(), "b".into(), "ts".into()];
    let (pg, hints) = Plan::select(
        Dialect::Postgres,
        &t,
        &arrays,
        &[
            "character varying(20)[]".into(),
            "time without time zone[]".into(),
            "numeric(10,2)[]".into(),
            "bytea[]".into(),
            "timestamp with time zone[]".into(),
        ],
        1,
    );
    assert_eq!(
        pg,
        r#"SELECT "tags"::text, "at"::text, "n"::text, "b"::text, "ts"::text FROM "app"."t" ORDER BY "tags"::text COLLATE "C" NULLS FIRST"#
    );
    assert!(hints.iter().all(|h| *h == Hint::Plain));
    assert!(!pg_native("text[]") && !pg_text_like("character varying(20)[]") && !pg_text_like("text[]"));
    assert!(pg_native("time without time zone") && pg_text_like("character varying(20)"));
    let (my, _) = Plan::select(Dialect::MySql, &t, &names, &["varchar".into(), "decimal".into(), "int".into()], 1);
    assert_eq!(my, "SELECT `code`, `n`, `addr` FROM `app`.`t` ORDER BY CAST(CONVERT(`code` USING utf8mb4) AS BINARY)");
    let (lite, _) = Plan::select(Dialect::Sqlite, &t, &names, &["text".into(), "".into(), "".into()], 1);
    assert_eq!(lite, r#"SELECT "code", "n", "addr" FROM "app"."t" ORDER BY "code" COLLATE BINARY"#);
}

/// A reader fed from a list of rows.
fn reader(rows: Vec<Vec<V>>, nk: usize, cancel: watch::Receiver<bool>) -> Reader {
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        for chunk in rows.chunks(2) {
            if tx.send(Ok(chunk.to_vec())).await.is_err() {
                return;
            }
        }
    });
    Reader {
        rx,
        buf: Vec::new().into_iter(),
        cancel,
        read: Default::default(),
        prev: None,
        nk,
        norms: vec![],
        note: None,
        side: "source",
        table: "t".into(),
    }
}

fn row(id: i64, v: &str) -> Vec<V> {
    vec![V::Int(id as i128), V::Text(v.into())]
}

#[tokio::test]
async fn merge_finds_every_category() {
    let (_tx, cancel) = watch::channel(false);
    let mut a = reader(vec![row(1, "a"), row(2, "b"), row(4, "d"), row(6, "f")], 1, cancel.clone());
    let mut b = reader(vec![row(2, "B"), row(3, "c"), row(4, "d"), row(7, "g"), row(8, "h")], 1, cancel);
    let mut seen = Vec::new();
    let counts = merge(&mut a, &mut b, 1..2, |d| {
        seen.push(match d {
            Diff::Changed(s, _, c) => format!("~{:?}{c:?}", s[0]),
            Diff::OnlySource(s) => format!("+{:?}", s[0]),
            Diff::OnlyTarget(t) => format!("-{:?}", t[0]),
        });
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(counts, Counts { identical: 1, different: 1, only_source: 2, only_target: 3 });
    assert_eq!(seen, ["+Int(1)", "~Int(2)[1]", "-Int(3)", "+Int(6)", "-Int(7)", "-Int(8)"]);
}

#[tokio::test]
async fn merge_refuses_a_key_out_of_order_or_repeated() {
    let (_tx, cancel) = watch::channel(false);
    let mut a = reader(vec![row(1, "a"), row(1, "b")], 1, cancel.clone());
    let mut b = reader(vec![], 1, cancel.clone());
    let err = merge(&mut a, &mut b, 1..2, |_| Ok(())).await.unwrap_err().to_string();
    assert!(err.contains("isn't unique"), "{err}");
    let mut a = reader(vec![row(2, "a"), row(1, "b")], 1, cancel.clone());
    let mut b = reader(vec![], 1, cancel);
    let err = merge(&mut a, &mut b, 1..2, |_| Ok(())).await.unwrap_err().to_string();
    assert!(err.contains("key order"), "{err}");
}

#[tokio::test]
async fn merge_stops_when_cancelled() {
    let (tx, cancel) = watch::channel(false);
    // A side that never ends.
    let (_keep, rx) = mpsc::channel::<Batch>(1);
    let mut a = Reader {
        rx,
        buf: Vec::new().into_iter(),
        cancel: cancel.clone(),
        read: Default::default(),
        prev: None,
        nk: 1,
        norms: vec![],
        note: None,
        side: "source",
        table: "t".into(),
    };
    let mut b = reader(vec![], 1, cancel);
    let t = tokio::spawn(async move { merge(&mut a, &mut b, 1..2, |_| Ok(())).await.map(|_| ()) });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    tx.send(true).unwrap();
    let r = tokio::time::timeout(std::time::Duration::from_secs(5), t).await.unwrap().unwrap();
    assert_eq!(r.unwrap_err().to_string(), CANCELLED);
}

async fn sqlite(path: &std::path::Path) -> Arc<Session> {
    let mut cfg = super::super::tests::sqlite_cfg(path);
    cfg.id = uuid::Uuid::new_v4().to_string();
    Arc::new(Session::open(&cfg, None, None).await.unwrap())
}

async fn exec(s: &Session, sql: &str) {
    let r = s.execute(sql.into(), None).await;
    assert_eq!(r.error, None, "{sql}");
}

fn request(job: u64, table: &str, target: &str) -> CompareRequest {
    CompareRequest {
        job,
        source: TableRef { namespace: "main".into(), table: table.into() },
        target: TableRef { namespace: "main".into(), table: target.into() },
        key: vec!["id".into()],
        exclude: vec!["updated_at".into()],
        cap: None,
    }
}

const ALL: ScriptOptions = ScriptOptions { insert: true, update: true, delete: true };

#[tokio::test]
async fn sqlite_compare_sync_and_compare_again() {
    let dir = std::env::temp_dir().join(format!("rustgrip-datacmp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let (src, tgt) = (sqlite(&dir.join("a.db")).await, sqlite(&dir.join("b.db")).await);
    let table = "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, big INTEGER, price REAL, raw BLOB, \
                 doc TEXT, updated_at TEXT, total INTEGER GENERATED ALWAYS AS (big + 1) VIRTUAL);";
    exec(&src, &format!("{table} CREATE TABLE extra_src (x);")).await;
    exec(&tgt, &format!("{} ALTER TABLE t ADD COLUMN only_here TEXT;", table)).await;
    exec(
        &src,
        "INSERT INTO t (id, name, big, price, raw, doc, updated_at) VALUES
           (1, 'same', 9007199254740993, 1.5, x'00ff', '{\"a\":1}', 'x'),
           (2, 'it''s \"new\"
line ✓', 9007199254740993, 0.1, x'01', NULL, 'x'),
           (3, '', NULL, NULL, NULL, '[]', 'x'),
           (4, 'only in source', 1, 2.5, x'00', NULL, 'x'),
           (6, 'cr' || char(13) || 'lf', 5, 1e300, NULL, NULL, 'x');",
    )
    .await;
    exec(
        &tgt,
        "INSERT INTO t (id, name, big, price, raw, doc, updated_at, only_here) VALUES
           (1, 'same', 9007199254740993, 1.5, x'00ff', '{\"a\":1}', 'changed but excluded', 'z'),
           (2, 'old', 9007199254740992, 0.1, x'02', NULL, 'x', NULL),
           (3, NULL, NULL, NULL, NULL, '[]', 'x', NULL),
           (5, 'only in target', 1, 1, NULL, NULL, 'x', NULL);",
    )
    .await;

    let r = compare("a", src.clone(), "b", tgt.clone(), request(1, "t", "t")).await.unwrap();
    assert_eq!(r.counts, Counts { identical: 1, different: 2, only_source: 2, only_target: 1 });
    assert_eq!((r.source_rows, r.target_rows), (5, 4));
    assert_eq!(r.key, ["id"]);
    assert_eq!(r.excluded, ["updated_at"]);
    assert_eq!(r.only_target_columns, ["only_here"]);
    assert!(r.complete);
    let names: Vec<&str> = r.key.iter().chain(&r.columns).map(String::as_str).collect();
    let changed: Vec<&str> = r.different[0].changed.iter().map(|&i| names[i]).collect();
    assert_eq!(changed, ["name", "big", "raw", "total"], "{names:?}");
    assert_eq!(r.different[1].changed.iter().map(|&i| names[i]).collect::<Vec<_>>(), ["name"], "'' vs NULL");
    assert_eq!(r.different[0].source[names.iter().position(|n| *n == "big").unwrap()], Value::from("9007199254740993"));

    let s = script(&[1], ScriptOptions { delete: false, ..ALL }, &["header".into()]).unwrap();
    assert!(s.sql.starts_with("-- header\n\nBEGIN;\n"), "{}", s.sql);
    assert!(!s.sql.contains("DELETE"), "no DELETE unless asked");
    assert!(!s.sql.contains("\"total\""), "generated columns aren't written: {}", s.sql);
    assert!(
        s.sql.contains(r#"UPDATE "main"."t" SET "name" = '', "#) || s.sql.contains(r#"SET "name" = ''"#),
        "{}",
        s.sql
    );
    assert_eq!(s.statements, 4);
    let full = script(&[1], ALL, &[]).unwrap();
    assert_eq!(full.statements, 5);
    assert!(full.sql.contains(r#"DELETE FROM "main"."t" WHERE "id" = 5;"#), "{}", full.sql);

    assert_eq!(apply("b", &tgt, &[1], ALL).await.unwrap(), 5);
    let again = compare("a", src.clone(), "b", tgt.clone(), request(2, "t", "t")).await.unwrap();
    assert_eq!(again.counts, Counts { identical: 5, different: 0, only_source: 0, only_target: 0 });
    // The excluded column was copied by the INSERTs.
    let r = tgt.execute("SELECT updated_at, total FROM t WHERE id = 4".into(), None).await;
    assert_eq!(r.results[0].rows[0], vec![Value::from("x"), Value::from(2)]);

    // The sync guard: the target changed since the comparison.
    exec(&src, "UPDATE t SET name = 'v2' WHERE id = 1; INSERT INTO t (id, name) VALUES (10, 'ten');").await;
    compare("a", src.clone(), "b", tgt.clone(), request(3, "t", "t")).await.unwrap();
    exec(&tgt, "DELETE FROM t WHERE id = 1;").await;
    let err = apply("b", &tgt, &[3], ALL).await.unwrap_err().to_string();
    assert!(err.contains("changed 0 rows instead of 1"), "{err}");
    let r = tgt.execute("SELECT COUNT(*) FROM t WHERE id = 10".into(), None).await;
    assert_eq!(r.results[0].rows[0][0], Value::from(0), "rolled back");

    // A cap: counts stay exact, the script can't be built from the kept rows, the file can.
    exec(&src, "WITH RECURSIVE c(x) AS (SELECT 100 UNION ALL SELECT x + 1 FROM c WHERE x < 1099) INSERT INTO t (id, name) SELECT x, 'n' || x FROM c;").await;
    let mut req = request(4, "t", "t");
    req.cap = Some(10);
    let r = compare("a", src.clone(), "b", tgt.clone(), req).await.unwrap();
    assert_eq!(r.counts.only_source, 1002);
    assert_eq!(r.only_source.len(), 10);
    assert!(!r.complete);
    assert!(script(&[4], ALL, &[]).unwrap_err().to_string().contains("save the full script"));
    let path = dir.join("sync.sql");
    let sessions: HashMap<String, Arc<Session>> = [("a".to_string(), src.clone()), ("b".into(), tgt.clone())].into();
    let n = save_full(&sessions, &[4], ALL, &["full".into()], path.to_str().unwrap()).await.unwrap();
    assert_eq!(n, 1002);
    let sql = std::fs::read_to_string(&path).unwrap();
    exec(&tgt, &sql).await;
    let again = compare("a", src.clone(), "b", tgt.clone(), request(5, "t", "t")).await.unwrap();
    assert_eq!(again.counts.identical, 1006);
    assert_eq!(again.counts.different + again.counts.only_source + again.counts.only_target, 0);

    // Errors: no key, key missing on one side, a key that isn't unique.
    let mut req = request(6, "t", "t");
    req.key = vec![];
    assert!(compare("a", src.clone(), "b", tgt.clone(), req).await.is_err());
    let mut req = request(7, "t", "t");
    req.key = vec!["nope".into()];
    assert!(compare("a", src.clone(), "b", tgt.clone(), req).await.unwrap_err().to_string().contains("nope"));
    let mut req = request(8, "t", "t");
    req.key = vec!["updated_at".into()];
    let err = compare("a", src.clone(), "b", tgt.clone(), req).await.unwrap_err().to_string();
    assert!(err.contains("isn't unique"), "{err}");

    release(&[1, 2, 3, 4, 5, 6, 7, 8]);
    assert!(progress(1).is_none());
    src.close().await;
    tgt.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn sqlite_tables_of_one_file_and_schema_sync_order() {
    let dir = std::env::temp_dir().join(format!("rustgrip-datacmp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let (src, tgt) = (sqlite(&dir.join("a.db")).await, sqlite(&dir.join("b.db")).await);
    let ddl = "PRAGMA foreign_keys = ON;
               CREATE TABLE parent (id INTEGER PRIMARY KEY, name TEXT);
               CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER NOT NULL REFERENCES parent(id), v TEXT);";
    exec(&src, ddl).await;
    exec(&tgt, ddl).await;
    exec(&src, "INSERT INTO parent VALUES (1, 'one'), (2, 'two'); INSERT INTO child VALUES (10, 2, 'a');").await;
    exec(&tgt, "INSERT INTO parent VALUES (1, 'one'), (3, 'three'); INSERT INTO child VALUES (11, 3, 'b');").await;
    let req = |job: u64, t: &str| {
        let mut r = request(job, t, t);
        r.exclude = vec![];
        r
    };
    compare("a", src.clone(), "b", tgt.clone(), req(20, "parent")).await.unwrap();
    compare("a", src.clone(), "b", tgt.clone(), req(21, "child")).await.unwrap();
    let s = script(&[20, 21], ALL, &[]).unwrap();
    let pos = |needle: &str| s.sql.find(needle).unwrap_or_else(|| panic!("{needle} in {}", s.sql));
    assert!(pos("PRAGMA defer_foreign_keys") < pos("DELETE FROM \"main\".\"child\""));
    assert!(pos("DELETE FROM \"main\".\"child\"") < pos("DELETE FROM \"main\".\"parent\""), "children first");
    assert!(pos("INSERT INTO \"main\".\"parent\"") < pos("INSERT INTO \"main\".\"child\""), "parents first");
    assert_eq!(apply("b", &tgt, &[20, 21], ALL).await.unwrap(), 4);
    for (job, t) in [(22, "parent"), (23, "child")] {
        let r = compare("a", src.clone(), "b", tgt.clone(), req(job, t)).await.unwrap();
        assert_eq!(r.counts.different + r.counts.only_source + r.counts.only_target, 0, "{t}");
    }

    // Two tables of the same file (the same session on both sides).
    exec(&src, "CREATE TABLE parent_copy AS SELECT * FROM parent; UPDATE parent_copy SET name = 'ONE' WHERE id = 1;")
        .await;
    let r = compare("a", src.clone(), "a", src.clone(), req(24, "parent")).await;
    // CREATE TABLE AS has no primary key, but the key is given.
    let r = r.unwrap();
    assert_eq!(r.counts.identical, 2);
    let mut cross = req(25, "parent");
    cross.target.table = "parent_copy".into();
    let r = compare("a", src.clone(), "a", src.clone(), cross).await.unwrap();
    assert_eq!(r.counts.different, 1);
    release(&[20, 21, 22, 23, 24, 25]);
    src.close().await;
    tgt.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn sqlite_self_reference_syncs_with_deferred_checks() {
    let dir = std::env::temp_dir().join(format!("rustgrip-datacmp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let (src, tgt) = (sqlite(&dir.join("a.db")).await, sqlite(&dir.join("b.db")).await);
    let ddl =
        "CREATE TABLE categories (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES categories(id), name TEXT);";
    exec(&src, ddl).await;
    exec(&tgt, ddl).await;
    // Row 2 now points at row 5, which only the source has: its UPDATE runs before the INSERT.
    exec(&src, "INSERT INTO categories VALUES (1, NULL, 'root'), (5, 1, 'new'), (2, 5, 'child');").await;
    exec(&tgt, "INSERT INTO categories VALUES (1, NULL, 'root'), (2, 1, 'child');").await;
    let mut req = request(40, "categories", "categories");
    req.exclude = vec![];
    compare("a", src.clone(), "b", tgt.clone(), req).await.unwrap();
    let s = script(&[40], ALL, &[]).unwrap();
    let pos = |needle: &str| s.sql.find(needle).unwrap_or_else(|| panic!("{needle} in {}", s.sql));
    assert!(pos("PRAGMA defer_foreign_keys = ON;") < pos("UPDATE"), "one table too: {}", s.sql);
    assert!(pos("UPDATE") < pos("INSERT"));
    assert_eq!(apply("b", &tgt, &[40], ALL).await.unwrap(), 2);
    let mut req = request(41, "categories", "categories");
    req.exclude = vec![];
    let again = compare("a", src.clone(), "b", tgt.clone(), req).await.unwrap();
    assert_eq!(again.counts, Counts { identical: 3, different: 0, only_source: 0, only_target: 0 });
    // The script's text runs as it is too.
    exec(&tgt, "UPDATE categories SET parent_id = 1 WHERE id = 2; DELETE FROM categories WHERE id = 5;").await;
    let mut req = request(42, "categories", "categories");
    req.exclude = vec![];
    compare("a", src.clone(), "b", tgt.clone(), req).await.unwrap();
    exec(&tgt, &script(&[42], ALL, &[]).unwrap().sql).await;
    let r = tgt.execute("SELECT parent_id FROM categories WHERE id = 2".into(), None).await;
    assert_eq!(r.results[0].rows[0][0], Value::from(5));
    release(&[40, 41, 42]);
    src.close().await;
    tgt.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

/// A plan written by hand: `id` (key) and `name` of `"app"."t"`, from and to `d`.
fn plan(d: Dialect, sequences: &[&str]) -> Plan {
    let names = vec!["id".to_string(), "name".into()];
    Plan {
        dialect: d,
        target_dialect: d,
        target: format!("{}.{}", quote_in(d, "app"), quote_in(d, "t")),
        target_label: "t".into(),
        source_names: names.clone(),
        target_names: names,
        source_types: vec!["integer".into(), "text".into()],
        target_types: vec!["integer".into(), "text".into()],
        nk: 1,
        ncmp: 1,
        source_norms: vec![None],
        target_norms: vec![None],
        insertable: vec![true, true],
        updatable: vec![true, true],
        overriding: false,
        sequences: sequences.iter().map(|s| s.to_string()).collect(),
        only_source_columns: vec![],
        only_target_columns: vec![],
        excluded: vec![],
    }
}

/// A finished comparison registered as job `id`, without reading any database.
fn done_job(id: u64, plan: Plan, kept: Kept) -> u64 {
    let counts = Counts {
        identical: 0,
        different: kept.different.len() as u64,
        only_source: kept.only_source.len() as u64,
        only_target: kept.only_target.len() as u64,
    };
    let t = TableRef { namespace: "app".into(), table: "t".into() };
    let (cancel, _) = watch::channel(false);
    let job = Arc::new(Job {
        cancel,
        source_read: Default::default(),
        target_read: Default::default(),
        done: std::sync::Mutex::new(Some(Arc::new(Done {
            request: CompareRequest {
                job: id,
                source: t.clone(),
                target: t,
                key: vec!["id".into()],
                exclude: vec![],
                cap: None,
            },
            source_conn: "a".into(),
            target_conn: "b".into(),
            plan,
            counts,
            kept,
        }))),
    });
    jobs().lock().unwrap().insert(id, job);
    id
}

#[test]
fn postgres_sequences_follow_the_written_keys() {
    let p = plan(Dialect::Postgres, &["id"]);
    assert_eq!(
        p.setvals(),
        [
            r#"SELECT setval(pg_get_serial_sequence('"app"."t"', 'id'), GREATEST((SELECT max("id") FROM "app"."t")::bigint + 1, nextval(pg_get_serial_sequence('"app"."t"', 'id'))), false);"#
        ]
    );
    let row = |id: i128, name: &str| vec![V::Int(id), V::Text(name.into())];
    // Inserts: the sequence comes after them, before COMMIT, and isn't counted as a row statement.
    let job = done_job(60, p, Kept { only_source: vec![row(7, "seven")], ..Default::default() });
    let s = script(&[job], ALL, &[]).unwrap();
    assert_eq!(s.statements, 1);
    let pos = |needle: &str| s.sql.find(needle).unwrap_or_else(|| panic!("{needle} in {}", s.sql));
    assert!(pos("INSERT INTO") < pos("-- SEQUENCES t: 1") && pos("SELECT setval(") < pos("COMMIT;"), "{}", s.sql);
    // Only DELETEs, or nothing chosen: no sequence to move.
    let job =
        done_job(61, plan(Dialect::Postgres, &["id"]), Kept { only_target: vec![row(3, "x")], ..Default::default() });
    assert!(!script(&[job], ALL, &[]).unwrap().sql.contains("setval"));
    let job =
        done_job(62, plan(Dialect::Postgres, &["id"]), Kept { only_source: vec![row(3, "x")], ..Default::default() });
    let only_delete = ScriptOptions { insert: false, update: false, delete: true };
    assert!(!script(&[job], only_delete, &[]).unwrap().sql.contains("setval"));
    // A column without a sequence, or another dialect: none.
    let job = done_job(63, plan(Dialect::Postgres, &[]), Kept { only_source: vec![row(3, "x")], ..Default::default() });
    assert!(!script(&[job], ALL, &[]).unwrap().sql.contains("setval"));
    release(&[60, 61, 62, 63]);
}

#[test]
fn keys_of_different_kinds_are_read_as_the_typed_side() {
    use KeyKind::*;
    assert_eq!(key_kind(Dialect::Postgres, "date"), Temporal);
    assert_eq!(key_kind(Dialect::Postgres, "timestamp(6) with time zone"), Temporal);
    assert_eq!(key_kind(Dialect::Postgres, "time without time zone"), Time);
    assert_eq!(key_kind(Dialect::Postgres, "numeric(30,0)"), Number);
    assert_eq!(key_kind(Dialect::Postgres, "date[]"), Text);
    assert_eq!(key_kind(Dialect::Postgres, "inet"), Text);
    assert_eq!(key_kind(Dialect::MySql, "binary"), Bytes);
    assert_eq!(key_kind(Dialect::MySql, "datetime"), Temporal);
    assert_eq!(key_kind(Dialect::Sqlite, "text"), Text);
    assert_eq!(key_kind(Dialect::Sqlite, "bigint"), Number);
    assert_eq!(key_kind(Dialect::Sqlite, "datetime"), Loose);
    assert_eq!(key_norm(Text, Temporal), Some(Temporal));
    assert_eq!(key_norm(Loose, Uuid), Some(Uuid));
    assert_eq!(key_norm(Bytes, Uuid), Some(Uuid));
    assert_eq!(key_norm(Temporal, Text), None, "only the text side changes");
    assert_eq!(key_norm(Text, Text), None);
    assert_eq!(key_norm(Number, Temporal), None);
    let day = NaiveDate::from_ymd_opt(2024, 1, 1).unwrap();
    assert_eq!(cmp_key(&V::Date(day), &norm_key(&V::Text("2024-01-01".into()), Temporal)), std::cmp::Ordering::Equal);
    let u = uuid::Uuid::parse_str("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11").unwrap();
    assert_eq!(norm_key(&V::Bytes(u.as_bytes().to_vec()), Uuid), V::Uuid(u));
    assert_eq!(norm_key(&V::Text("A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11".into()), Uuid), V::Uuid(u));
    assert_eq!(norm_key(&V::Text("not a date".into()), Temporal), V::Text("not a date".into()));
    assert!(same(&V::Uuid(u), &V::Bytes(u.as_bytes().to_vec())));
}

fn reader_as(rows: Vec<Vec<V>>, norm: Option<KeyKind>, side: &'static str, cancel: watch::Receiver<bool>) -> Reader {
    let mut r = reader(rows, 1, cancel);
    r.norms = vec![norm];
    r.note = norm.and_then(|_| key_note(&["id"]));
    r.side = side;
    r
}

#[tokio::test]
async fn merge_matches_a_date_key_with_its_text() {
    let (_tx, cancel) = watch::channel(false);
    let day = |d: u32| V::Date(NaiveDate::from_ymd_opt(2024, 1, d).unwrap());
    let text = |s: &str| V::Text(s.into());
    // Postgres orders(id date) against a SQLite copy where id is TEXT.
    let src = vec![vec![day(1), text("a")], vec![day(2), text("b")], vec![day(10), text("c")]];
    let tgt = vec![
        vec![text("2024-01-01"), text("a")],
        vec![text("2024-01-02"), text("B")],
        vec![text("2024-01-10"), text("c")],
    ];
    let mut a = reader_as(src.clone(), None, "source", cancel.clone());
    let mut b = reader_as(tgt.clone(), Some(KeyKind::Temporal), "target", cancel.clone());
    let mut changed = Vec::new();
    let counts = merge(&mut a, &mut b, 1..2, |d| {
        if let Diff::Changed(_, t, _) = d {
            changed.push(t[0].clone());
        }
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(counts, Counts { identical: 2, different: 1, only_source: 0, only_target: 0 });
    assert_eq!(changed, [text("2024-01-02")], "the target's row as it is, for its UPDATE");
    // Text dates written in two ways don't sort as dates: refused, with why.
    let mixed = vec![vec![text("2024-01-01 12:00"), text("a")], vec![text("2024-01-01T08:00:00"), text("b")]];
    let mut a = reader_as(src, None, "source", cancel.clone());
    let mut b = reader_as(mixed, Some(KeyKind::Temporal), "target", cancel);
    let err = merge(&mut a, &mut b, 1..2, |_| Ok(())).await.unwrap_err().to_string();
    assert!(
        err.contains("didn't come in key order") && err.contains("Its key column id is compared by value"),
        "{err}"
    );
}

#[tokio::test]
async fn sqlite_integer_key_against_a_text_key() {
    let dir = std::env::temp_dir().join(format!("rustgrip-datacmp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let (src, tgt) = (sqlite(&dir.join("a.db")).await, sqlite(&dir.join("b.db")).await);
    exec(&src, "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t VALUES (1, 'a'), (2, 'b'), (4, 'd');")
        .await;
    exec(
        &tgt,
        "CREATE TABLE t (id TEXT PRIMARY KEY, v TEXT); INSERT INTO t VALUES ('1', 'a'), ('2', 'old'), ('3', 'c');",
    )
    .await;
    let req = |job: u64| {
        let mut r = request(job, "t", "t");
        r.exclude = vec![];
        r
    };
    let r = compare("a", src.clone(), "b", tgt.clone(), req(50)).await.unwrap();
    assert_eq!(r.counts, Counts { identical: 1, different: 1, only_source: 1, only_target: 1 });
    let s = script(&[50], ALL, &[]).unwrap();
    assert!(s.sql.contains(r#"UPDATE "main"."t" SET "v" = 'b' WHERE "id" = '2';"#), "the target's key: {}", s.sql);
    assert_eq!(apply("b", &tgt, &[50], ALL).await.unwrap(), 3);
    let again = compare("a", src.clone(), "b", tgt.clone(), req(51)).await.unwrap();
    assert_eq!(again.counts, Counts { identical: 3, different: 0, only_source: 0, only_target: 0 });
    // '10' sorts before '4' as text: the keys can't be matched in one pass, said so.
    exec(&tgt, "INSERT INTO t VALUES ('10', 'ten');").await;
    let err = compare("a", src.clone(), "b", tgt.clone(), req(52)).await.unwrap_err().to_string();
    assert!(err.contains("target table t didn't come in key order") && err.contains("Its key column id"), "{err}");
    release(&[50, 51, 52]);
    src.close().await;
    tgt.close().await;
    let _ = std::fs::remove_dir_all(dir);
}
