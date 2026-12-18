//! Tests against a real PostgreSQL server, skipped unless `RUSTGRIP_TEST_PG` names one:
//! `RUSTGRIP_TEST_PG=127.0.0.1:5432` (user `postgres`, password in `RUSTGRIP_TEST_PG_PASSWORD`
//! if needed). They create and drop the schema `rustgrip_test`, and the databases
//! `rustgrip_dump_src` / `rustgrip_dump_target` / `rustgrip_explain_live`.

use super::{Session, Value};
use crate::config::{ConnectionConfig, DbKind};

/// The query parameter tests share the schema rustgrip_params_test: one at a time.
static PARAMS_SCHEMA: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) async fn open() -> Option<Session> {
    open_db("postgres").await
}

async fn open_db(database: &str) -> Option<Session> {
    let addr = std::env::var("RUSTGRIP_TEST_PG").ok()?;
    let (host, port) = addr.rsplit_once(':').unwrap_or((&addr, "5432"));
    let cfg = ConnectionConfig {
        id: format!("pg-{}", uuid::Uuid::new_v4()),
        name: "pg".into(),
        kind: DbKind::Postgres,
        host: host.into(),
        port: port.parse().unwrap(),
        user: "postgres".into(),
        database: Some(database.into()),
        file_path: None,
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
    };
    let password = std::env::var("RUSTGRIP_TEST_PG_PASSWORD").ok();
    Some(Session::open(&cfg, password.as_deref(), None).await.unwrap())
}

async fn run(s: &Session, sql: &str) {
    let r = s.execute(sql.into(), None).await;
    assert_eq!(r.error, None, "{sql}");
}

async fn rows(s: &Session, sql: &str) -> Vec<Vec<Value>> {
    let r = s.execute(sql.into(), None).await;
    assert_eq!(r.error, None, "{sql}");
    r.results.into_iter().next().unwrap().rows
}

const SCHEMA: &str = r#"
DROP SCHEMA IF EXISTS rustgrip_test CASCADE;
CREATE SCHEMA rustgrip_test;
CREATE TABLE rustgrip_test.customer (
  id serial PRIMARY KEY,
  email text NOT NULL UNIQUE,
  "Name" varchar(80) COLLATE "C" DEFAULT 'anon'
);
COMMENT ON TABLE rustgrip_test.customer IS 'People who buy';
COMMENT ON COLUMN rustgrip_test.customer.email IS 'It''s unique';
CREATE TABLE rustgrip_test."Order" (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  customer_id int NOT NULL REFERENCES rustgrip_test.customer(id) ON DELETE CASCADE,
  total numeric(10,2) CHECK (total >= 0),
  doubled numeric GENERATED ALWAYS AS (total * 2) STORED,
  tags text[],
  nums int[],
  meta jsonb,
  at timestamptz DEFAULT now()
);
CREATE INDEX order_total_idx ON rustgrip_test."Order" (total DESC) WHERE total > 0;
CREATE UNLOGGED TABLE rustgrip_test.scratch (k int);
CREATE FUNCTION rustgrip_test.noop() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
CREATE TRIGGER order_noop BEFORE INSERT ON rustgrip_test."Order" FOR EACH ROW EXECUTE FUNCTION rustgrip_test.noop();
CREATE VIEW rustgrip_test.big_orders AS SELECT id, total FROM rustgrip_test."Order" WHERE total > 100;
CREATE MATERIALIZED VIEW rustgrip_test.totals AS SELECT customer_id, sum(total) AS s FROM rustgrip_test."Order" GROUP BY 1;
INSERT INTO rustgrip_test.customer (email, "Name") VALUES ('a@x', 'Ann'), ('b@x', 'O''Brien'), ('c@x', NULL);
INSERT INTO rustgrip_test."Order" (customer_id, total, tags, nums, meta) VALUES
  (1, 10.5, '{a,"b c",NULL,"q\\\"x"}', '{1,NULL,3}', '{"k": [1, 2]}'), (2, 150, NULL, NULL, NULL), (3, 0, '{}', '{}', 'null');
"#;

const TABLES: [&str; 3] = ["customer", "Order", "scratch"];

#[tokio::test]
async fn postgres_ddl_and_dump_restore() {
    let Some(s) = open().await else { return };
    run(&s, SCHEMA).await;

    let mut before = Vec::new();
    for t in TABLES.iter().chain(&["big_orders", "totals"]) {
        let ddl = s.table_ddl("rustgrip_test", t).await.unwrap();
        println!("---- {t}\n{ddl}");
        before.push(ddl);
    }
    // The DDL of each table runs as is on a fresh schema.
    run(&s, "DROP SCHEMA rustgrip_test CASCADE; CREATE SCHEMA rustgrip_test;").await;
    // Functions aren't part of a table's DDL: the trigger's one comes back first.
    run(&s, "CREATE FUNCTION rustgrip_test.noop() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$")
        .await;
    for ddl in &before[..2] {
        run(&s, ddl).await;
    }
    run(&s, SCHEMA).await;

    // Dump with data, drop everything, restore: same structure, same rows, sequences continue.
    let dir = std::env::temp_dir().join(format!("rustgrip-pg-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let dump = dir.join("dump.sql");
    s.dump_schema("rustgrip_test", &dump.to_string_lossy(), true).await.unwrap();
    let text = std::fs::read_to_string(&dump).unwrap();
    println!("---- dump\n{text}");
    let snapshot = r#"SELECT c.id, c.email, c."Name", o.id, o.total, o.doubled, o.tags::text, o.nums::text, o.meta::text
           FROM rustgrip_test.customer c JOIN rustgrip_test."Order" o ON o.customer_id = c.id ORDER BY o.id"#;
    let rows_before = rows(&s, snapshot).await;

    run(&s, "DROP SCHEMA rustgrip_test CASCADE;").await;
    run(&s, &text).await;
    assert_eq!(rows(&s, snapshot).await, rows_before);
    // Same structure, triggers (and their function), views and materialized views included.
    for (t, ddl) in TABLES.iter().chain(&["big_orders", "totals"]).zip(&before) {
        assert_eq!(&s.table_ddl("rustgrip_test", t).await.unwrap(), ddl, "{t} after restore");
    }
    run(&s, "INSERT INTO rustgrip_test.customer (email) VALUES ('d@x')").await;
    run(&s, r#"INSERT INTO rustgrip_test."Order" (customer_id, total) VALUES (4, 1)"#).await;
    // Restoring twice works too (the dump drops what it recreates).
    run(&s, &text).await;

    // Structure only.
    s.dump_schema("rustgrip_test", &dump.to_string_lossy(), false).await.unwrap();
    run(&s, &std::fs::read_to_string(&dump).unwrap()).await;
    assert_eq!(rows(&s, "SELECT count(*) FROM rustgrip_test.customer").await[0][0], Value::from(0));

    run(&s, "DROP SCHEMA rustgrip_test CASCADE;").await;
    s.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn postgres_results_past_the_cap() {
    let Some(s) = open().await else { return };
    let r = s.execute("SELECT g AS x FROM generate_series(1, 25001) g ORDER BY g; SELECT 'after'".into(), None).await;
    assert_eq!(r.error, None);
    let first = &r.results[0];
    let cursor = first.cursor.expect("more rows");
    let mut all: Vec<i64> = first.rows.iter().map(|r| r[0].as_i64().unwrap()).collect();
    loop {
        let page = s.fetch_rows(cursor, 10_000).await.unwrap();
        all.extend(page.rows.iter().map(|r| r[0].as_i64().unwrap()));
        if !page.more {
            assert_eq!(page.rest.len(), 1);
            break;
        }
    }
    assert_eq!(all, (1..=25_001).collect::<Vec<_>>());

    // A new query releases a paused result.
    let r = s.execute("SELECT g FROM generate_series(1, 30000) g".into(), None).await;
    let cursor = r.results[0].cursor.unwrap();
    assert_eq!(rows(&s, "SELECT 42").await[0][0], Value::from(42));
    assert!(s.fetch_rows(cursor, 10).await.is_err());
    s.close().await;
}

/// Mutual TLS, skipped unless `RUSTGRIP_TEST_PG_MTLS` names a server set up for it (`host:port`,
/// `hostssl ... cert` in pg_hba.conf) and `RUSTGRIP_TEST_PG_MTLS_CERTS` the folder holding
/// `ca.crt`, `client.crt` / `client.key` (CN=postgres, signed by the CA), `client-enc.key` (the
/// same key with a passphrase) and `rogue.crt` / `rogue.key` (self-signed).
#[tokio::test]
async fn postgres_client_certificates() {
    use crate::config::SslMode;
    let (Ok(addr), Ok(dir)) = (std::env::var("RUSTGRIP_TEST_PG_MTLS"), std::env::var("RUSTGRIP_TEST_PG_MTLS_CERTS"))
    else {
        return;
    };
    let (host, port) = addr.rsplit_once(':').unwrap();
    let file = |name: &str| Some(format!("{dir}/{name}"));
    let mut cfg = super::tests::sqlite_cfg(std::path::Path::new("x.db"));
    cfg.kind = DbKind::Postgres;
    cfg.host = host.into();
    cfg.port = port.parse().unwrap();
    cfg.user = "postgres".into();
    cfg.ssl_mode = SslMode::VerifyFull;
    cfg.ssl_ca = file("ca.crt");
    let err = |r: crate::error::Result<Session>| r.err().expect("should fail").to_string();
    assert!(!err(Session::open(&cfg, None, None).await).is_empty(), "the server wants a certificate");

    cfg.ssl_cert = file("client.crt");
    cfg.ssl_key = file("client.key");
    for mode in [SslMode::VerifyFull, SslMode::VerifyCa, SslMode::Require, SslMode::Prefer] {
        let mut c = cfg.clone();
        c.ssl_mode = mode;
        let s = Session::open(&c, None, None).await.unwrap();
        assert_eq!(rows(&s, "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()").await[0][0], Value::Bool(true));
        s.close().await;
    }

    let mut c = cfg.clone();
    c.ssl_key = file("rogue.key");
    assert_eq!(err(Session::open(&c, None, None).await), "The client key doesn't match the client certificate");
    c.ssl_key = file("client-enc.key");
    assert!(err(Session::open(&c, None, None).await).contains("protected by a passphrase"));
    c.ssl_cert = file("rogue.crt");
    c.ssl_key = file("rogue.key");
    let e = err(Session::open(&c, None, None).await);
    assert!(e.starts_with("The server rejected the client certificate ("), "{e}");
}

// ---- schema compare --------------------------------------------------------------------------
// The snapshots of these two schemas are the fixtures of the frontend's comparison test
// (src/fixtures/schemaCompare), which also writes the migration script generated from them;
// this test runs that script on B and checks B then has A's structure.

const CMP_A: &str = r#"
DROP SCHEMA IF EXISTS rustgrip_cmp_a CASCADE;
CREATE SCHEMA rustgrip_cmp_a;
CREATE TABLE rustgrip_cmp_a.customer (
  id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
  email varchar(200) NOT NULL,
  name text DEFAULT 'anon',
  created_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT customer_email_key UNIQUE (email)
);
CREATE TABLE rustgrip_cmp_a.product (
  id serial PRIMARY KEY,
  sku text NOT NULL,
  price numeric(12,2) CONSTRAINT product_price_check CHECK (price >= 0)
);
CREATE INDEX product_sku_lower ON rustgrip_cmp_a.product (lower(sku));
CREATE TABLE rustgrip_cmp_a."order" (
  id serial PRIMARY KEY,
  customer_id bigint NOT NULL REFERENCES rustgrip_cmp_a.customer(id) ON DELETE CASCADE,
  product_id int REFERENCES rustgrip_cmp_a.product(id),
  qty int NOT NULL DEFAULT 1,
  note varchar(50)
);
CREATE INDEX order_customer_idx ON rustgrip_cmp_a."order" (customer_id);
CREATE TABLE rustgrip_cmp_a.audit (id bigserial PRIMARY KEY, at timestamptz DEFAULT now(), what text);
CREATE VIEW rustgrip_cmp_a.big_orders AS SELECT id, qty FROM rustgrip_cmp_a."order" WHERE qty > 10;
CREATE VIEW rustgrip_cmp_a.huge_orders AS SELECT id FROM rustgrip_cmp_a.big_orders WHERE qty > 100;
"#;

const CMP_B: &str = r#"
DROP SCHEMA IF EXISTS rustgrip_cmp_b CASCADE;
CREATE SCHEMA rustgrip_cmp_b;
CREATE TABLE rustgrip_cmp_b.customer (
  id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
  email varchar(100),
  name text,
  legacy_code text,
  created_at timestamptz DEFAULT now()
);
CREATE TABLE rustgrip_cmp_b.product (id serial PRIMARY KEY, sku varchar(20) NOT NULL, price numeric(12,2));
CREATE TABLE rustgrip_cmp_b."order" (
  id serial PRIMARY KEY,
  customer_id int NOT NULL REFERENCES rustgrip_cmp_b.customer(id),
  qty smallint NOT NULL DEFAULT 1,
  note text
);
CREATE INDEX order_qty_idx ON rustgrip_cmp_b."order" (qty);
CREATE TABLE rustgrip_cmp_b.old_stuff (id int PRIMARY KEY, label text CHECK (label <> ''));
CREATE VIEW rustgrip_cmp_b.big_orders AS SELECT id FROM rustgrip_cmp_b."order" WHERE qty > 5;
CREATE VIEW rustgrip_cmp_b.stale AS SELECT 1 AS one;
"#;

/// A snapshot as JSON, without its schema name and with columns in name order (a column added
/// by the script comes last), so two schemas of the same structure compare equal.
fn neutral(snapshot: &super::snapshot::SchemaSnapshot, ns: &str) -> serde_json::Value {
    let text = serde_json::to_string(snapshot).unwrap().replace(ns, "NS");
    let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
    for t in v["tables"].as_array_mut().unwrap() {
        t["columns"].as_array_mut().unwrap().sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    }
    v
}

#[tokio::test]
async fn postgres_schema_compare_round_trip() {
    let Some(s) = open().await else { return };
    run(&s, CMP_A).await;
    run(&s, CMP_B).await;
    let a = s.schema_snapshot("rustgrip_cmp_a").await.unwrap();
    let b = s.schema_snapshot("rustgrip_cmp_b").await.unwrap();

    let customer = a.tables.iter().find(|t| t.name == "customer").unwrap();
    assert_eq!(customer.columns[0].extra.as_deref(), Some("identity"));
    let email_key = customer.indexes.iter().find(|i| i.name == "customer_email_key").unwrap();
    assert!(email_key.unique && email_key.constraint && !email_key.primary);
    let product = a.tables.iter().find(|t| t.name == "product").unwrap();
    assert_eq!(product.checks[0].definition, "CHECK ((price >= (0)::numeric))");
    let lower = product.indexes.iter().find(|i| i.name == "product_sku_lower").unwrap();
    assert_eq!(lower.columns, ["(expression)"]);
    assert!(a.tables.iter().any(|t| t.name == "big_orders" && t.kind == "view" && t.definition.is_some()));

    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/fixtures/schemaCompare");
    let json = |x: &super::snapshot::SchemaSnapshot| serde_json::to_string_pretty(x).unwrap() + "\n";
    if std::env::var("RUSTGRIP_UPDATE_FIXTURES").is_ok() {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pg-a.json"), json(&a)).unwrap();
        std::fs::write(dir.join("pg-b.json"), json(&b)).unwrap();
    } else {
        let stale =
            "fixtures differ from this server's catalogs: rerun with RUSTGRIP_UPDATE_FIXTURES=1, then `npx vitest -u`";
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap().replace("\r\n", "\n");
        assert_eq!(read("pg-a.json"), json(&a), "{stale}");
        assert_eq!(read("pg-b.json"), json(&b), "{stale}");
        // The script, destructive changes included, brings B to A's structure.
        run(&s, &read("pg-migration.sql")).await;
        let after = s.schema_snapshot("rustgrip_cmp_b").await.unwrap();
        assert_eq!(neutral(&after, "rustgrip_cmp_b"), neutral(&a, "rustgrip_cmp_a"));
    }
    run(&s, "DROP SCHEMA rustgrip_cmp_a CASCADE; DROP SCHEMA rustgrip_cmp_b CASCADE;").await;
    s.close().await;
}

/// Types, domains, functions, triggers, views on views, materialized views, partitions,
/// inheritance, sequences with options, an extension: built in a database of its own.
const FULL_SCHEMA: &str = r#"
SET check_function_bodies = false;
CREATE EXTENSION IF NOT EXISTS citext; -- (ext)
CREATE SCHEMA rustgrip_dump;
CREATE TYPE rustgrip_dump.mood AS ENUM ('sad', 'ok', 'it''s great');
CREATE DOMAIN rustgrip_dump.good_mood AS rustgrip_dump.mood DEFAULT 'ok' NOT NULL CHECK (VALUE <> 'sad');
CREATE DOMAIN rustgrip_dump.positive AS numeric(10,2) CONSTRAINT positive_check CHECK (VALUE >= 0);
COMMENT ON DOMAIN rustgrip_dump.positive IS 'Zero or more';
CREATE TYPE rustgrip_dump.price AS (amount rustgrip_dump.positive, currency text COLLATE "C");
CREATE TYPE rustgrip_dump.floatrange AS RANGE (subtype = float8, subtype_diff = float8mi);
CREATE FUNCTION rustgrip_dump.is_even(n int) RETURNS boolean LANGUAGE sql IMMUTABLE RETURN n % 2 = 0;
COMMENT ON FUNCTION rustgrip_dump.is_even(int) IS 'Even?';
CREATE FUNCTION rustgrip_dump.next_code() RETURNS text LANGUAGE sql
  AS $$ SELECT 'C-' || count(*) FROM rustgrip_dump.item $$;
CREATE FUNCTION rustgrip_dump.stamp() RETURNS trigger LANGUAGE plpgsql
  AS $$ BEGIN NEW.note := coalesce(NEW.note, '') || ' [fired]'; RETURN NEW; END $$;
CREATE FUNCTION rustgrip_dump.stamp_event() RETURNS trigger LANGUAGE plpgsql
  AS $$ BEGIN NEW.kind := coalesce(NEW.kind, 'none'); RETURN NEW; END $$;
CREATE PROCEDURE rustgrip_dump.reset_notes(p_note text) LANGUAGE sql
  AS $$ UPDATE rustgrip_dump.item SET note = p_note $$;
CREATE TABLE rustgrip_dump.item (
  id int GENERATED ALWAYS AS IDENTITY (START WITH 100 INCREMENT BY 5) PRIMARY KEY,
  code text DEFAULT rustgrip_dump.next_code(),
  qty int CHECK (rustgrip_dump.is_even(qty)),
  mood rustgrip_dump.good_mood,
  moods rustgrip_dump.mood[],
  price rustgrip_dump.price,
  span rustgrip_dump.floatrange,
  tag citext,
  note text
);
CREATE TRIGGER item_stamp BEFORE INSERT ON rustgrip_dump.item FOR EACH ROW EXECUTE FUNCTION rustgrip_dump.stamp();
INSERT INTO rustgrip_dump.item (qty, mood, moods, price, span, tag) VALUES
  (2, 'it''s great', '{ok,sad}', '(9.50,EUR)', '[1.5,2)', 'Abc'),
  (4, 'ok', NULL, NULL, 'empty', NULL),
  (6, 'it''s great', '{}', '(0,USD)', NULL, 'x');
CREATE VIEW rustgrip_dump.happy_items AS
  SELECT id, code, qty FROM rustgrip_dump.item WHERE mood::rustgrip_dump.mood = 'it''s great';
CREATE VIEW rustgrip_dump.big_happy AS SELECT id FROM rustgrip_dump.happy_items WHERE qty > 2;
CREATE MATERIALIZED VIEW rustgrip_dump.a_mood_counts AS
  SELECT h.id, i.mood FROM rustgrip_dump.big_happy h JOIN rustgrip_dump.item i USING (id);
CREATE INDEX a_mood_counts_id ON rustgrip_dump.a_mood_counts (id);
CREATE MATERIALIZED VIEW rustgrip_dump.empty_mat AS SELECT 1 AS one WITH NO DATA;
CREATE FUNCTION rustgrip_dump.happy_count() RETURNS bigint LANGUAGE sql
  BEGIN ATOMIC SELECT count(*) FROM rustgrip_dump.happy_items; END;
CREATE TABLE rustgrip_dump.event (
  id bigint GENERATED BY DEFAULT AS IDENTITY, at date NOT NULL, kind text, PRIMARY KEY (id, at, kind)
) PARTITION BY RANGE (at);
CREATE TABLE rustgrip_dump.event_2025 PARTITION OF rustgrip_dump.event
  FOR VALUES FROM ('2025-01-01') TO ('2026-01-01');
CREATE TABLE rustgrip_dump.event_2026 PARTITION OF rustgrip_dump.event
  FOR VALUES FROM ('2026-01-01') TO ('2027-01-01') PARTITION BY LIST (kind);
CREATE TABLE rustgrip_dump.event_2026_a PARTITION OF rustgrip_dump.event_2026 FOR VALUES IN ('a');
CREATE TABLE rustgrip_dump.event_2026_rest PARTITION OF rustgrip_dump.event_2026 DEFAULT;
CREATE TABLE rustgrip_dump.event_other PARTITION OF rustgrip_dump.event
  (CONSTRAINT old CHECK (at < '2030-01-01')) DEFAULT;
CREATE INDEX event_kind ON rustgrip_dump.event (kind);
CREATE TRIGGER event_stamp BEFORE INSERT ON rustgrip_dump.event
  FOR EACH ROW EXECUTE FUNCTION rustgrip_dump.stamp_event();
INSERT INTO rustgrip_dump.event (at, kind) VALUES
  ('2025-03-01', 'a'), ('2026-02-01', 'a'), ('2026-02-02', 'b'), ('2020-01-01', 'c'), ('2025-04-01', NULL);
CREATE SEQUENCE rustgrip_dump.ticket START 1000 INCREMENT 10 MAXVALUE 99999 CYCLE;
SELECT nextval('rustgrip_dump.ticket'), nextval('rustgrip_dump.ticket');
CREATE TABLE rustgrip_dump.base (id serial, label text DEFAULT 'b');
CREATE TABLE rustgrip_dump.child (extra int, CHECK (extra > 0)) INHERITS (rustgrip_dump.base);
INSERT INTO rustgrip_dump.base (label) VALUES ('parent row');
INSERT INTO rustgrip_dump.child (label, extra) VALUES ('child row', 1), (DEFAULT, 2);
"#;

/// Owners, grants (columns too) and row-level security, with the roles of `ROLES`
/// (`rustgrip_dump_gone` is dropped before the last restore, to check it's skipped).
const ACCESS_SCHEMA: &str = r#"
ALTER TABLE rustgrip_dump.base OWNER TO rustgrip_dump_reader;
ALTER TYPE rustgrip_dump.mood OWNER TO rustgrip_dump_reader;
REVOKE USAGE ON TYPE rustgrip_dump.mood FROM PUBLIC;
ALTER FUNCTION rustgrip_dump.stamp() OWNER TO rustgrip_dump_reader;
REVOKE EXECUTE ON FUNCTION rustgrip_dump.is_even(int) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION rustgrip_dump.is_even(int) TO rustgrip_dump_reader;
GRANT USAGE ON SCHEMA rustgrip_dump TO rustgrip_dump_reader;
GRANT SELECT ON rustgrip_dump.happy_items TO PUBLIC;
GRANT USAGE, SELECT ON SEQUENCE rustgrip_dump.ticket TO rustgrip_dump_reader;
ALTER SEQUENCE rustgrip_dump.ticket OWNER TO rustgrip_dump_gone;
GRANT SELECT ON SEQUENCE rustgrip_dump.item_id_seq TO rustgrip_dump_reader;
CREATE TABLE rustgrip_dump.secret (id int PRIMARY KEY, owner_name text, body text);
INSERT INTO rustgrip_dump.secret VALUES (1, 'rustgrip_dump_reader', 'mine'), (2, 'someone', 'theirs');
GRANT SELECT, INSERT ON rustgrip_dump.secret TO rustgrip_dump_reader;
GRANT SELECT ON rustgrip_dump.secret TO rustgrip_dump_gone WITH GRANT OPTION;
GRANT UPDATE (body), REFERENCES (id) ON rustgrip_dump.secret TO rustgrip_dump_reader;
ALTER TABLE rustgrip_dump.secret ENABLE ROW LEVEL SECURITY;
ALTER TABLE rustgrip_dump.secret FORCE ROW LEVEL SECURITY;
CREATE POLICY own_rows ON rustgrip_dump.secret AS PERMISSIVE FOR SELECT
  TO rustgrip_dump_reader, rustgrip_dump_gone USING (owner_name = current_user);
CREATE POLICY no_spam ON rustgrip_dump.secret AS RESTRICTIVE FOR ALL USING (true) WITH CHECK (body <> 'spam');
CREATE POLICY gone_only ON rustgrip_dump.secret FOR INSERT TO rustgrip_dump_gone WITH CHECK (id > 100);
ALTER TABLE rustgrip_dump.event ENABLE ROW LEVEL SECURITY;
"#;

const ROLES: [&str; 2] = ["rustgrip_dump_reader", "rustgrip_dump_gone"];

/// Owners, ACLs and row security of the schema's objects, and its policies.
const ACCESS_SNAPSHOT: [&str; 6] = [
    "SELECT relname::text, pg_get_userbyid(relowner)::text, relacl::text, relrowsecurity, relforcerowsecurity \
     FROM pg_class WHERE relnamespace = 'rustgrip_dump'::regnamespace ORDER BY 1",
    "SELECT attrelid::regclass::text, attname::text, attacl::text FROM pg_attribute \
     WHERE attacl IS NOT NULL AND attrelid IN (SELECT oid FROM pg_class WHERE relnamespace = 'rustgrip_dump'::regnamespace) \
     ORDER BY 1, 2",
    "SELECT proname::text, pg_get_userbyid(proowner)::text, proacl::text FROM pg_proc \
     WHERE pronamespace = 'rustgrip_dump'::regnamespace ORDER BY 1",
    "SELECT typname::text, pg_get_userbyid(typowner)::text, typacl::text FROM pg_type \
     WHERE typnamespace = 'rustgrip_dump'::regnamespace ORDER BY 1",
    "SELECT pg_get_userbyid(nspowner)::text, nspacl::text FROM pg_namespace WHERE nspname = 'rustgrip_dump'",
    "SELECT tablename::text, policyname::text, permissive, roles::text, cmd, qual, with_check FROM pg_policies \
     WHERE schemaname = 'rustgrip_dump' ORDER BY 1, 2",
];

/// What a restore is compared on: rows of each table (partitions and children counted once),
/// views, functions, sequences, triggers.
const FULL_SNAPSHOT: [&str; 7] = [
    "SELECT id, code, qty, mood::text, moods::text, price::text, span::text, tag::text, note \
     FROM rustgrip_dump.item ORDER BY id",
    "SELECT tableoid::regclass::text, id, at::text, kind FROM rustgrip_dump.event ORDER BY id",
    "SELECT tableoid::regclass::text, id, label FROM rustgrip_dump.base ORDER BY id",
    "SELECT * FROM rustgrip_dump.big_happy ORDER BY id",
    "SELECT id, mood::text FROM rustgrip_dump.a_mood_counts ORDER BY id",
    "SELECT rustgrip_dump.happy_count(), rustgrip_dump.is_even(3), last_value, is_called FROM rustgrip_dump.ticket",
    "SELECT tgname::text FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
     JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'rustgrip_dump' AND NOT tgisinternal \
     ORDER BY 1",
];

async fn snapshot(s: &Session) -> Vec<Vec<Vec<Value>>> {
    let mut out = Vec::new();
    for q in FULL_SNAPSHOT.iter().chain(&ACCESS_SNAPSHOT) {
        out.push(rows(s, q).await);
    }
    out
}

/// A dump without its first lines (schema, server, date).
fn dump_body(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap().lines().skip(3).collect::<Vec<_>>().join("\n")
}

#[tokio::test]
async fn postgres_full_schema_restores_into_an_empty_database() {
    let Some(admin) = open().await else { return };
    for db in ["rustgrip_dump_src", "rustgrip_dump_target"] {
        run(&admin, &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)")).await;
        run(&admin, &format!("CREATE DATABASE {db}")).await;
    }
    for role in ROLES {
        run(&admin, &format!("DROP ROLE IF EXISTS {role}; CREATE ROLE {role}")).await;
    }
    let src = open_db("rustgrip_dump_src").await.unwrap();
    // A column type from an extension, when the server has one of these (contrib may be missing).
    let available = rows(
        &src,
        "SELECT name::text FROM pg_available_extensions WHERE name IN ('citext', 'ltree') ORDER BY name LIMIT 1",
    )
    .await;
    let ext = available.first().and_then(|r| r[0].as_str()).map(str::to_owned);
    let schema = match &ext {
        Some(e) => FULL_SCHEMA.replace("citext", e),
        None => {
            FULL_SCHEMA.replace("CREATE EXTENSION IF NOT EXISTS citext; -- (ext)", "").replace("tag citext", "tag text")
        }
    };
    run(&src, &schema).await;
    run(&src, ACCESS_SCHEMA).await;

    let relations = [
        "item",
        "happy_items",
        "big_happy",
        "a_mood_counts",
        "empty_mat",
        "event",
        "event_2025",
        "event_2026",
        "event_2026_a",
        "event_2026_rest",
        "event_other",
        "base",
        "child",
    ];
    let mut ddl = Vec::new();
    for r in relations {
        let d = src.table_ddl("rustgrip_dump", r).await.unwrap();
        println!("---- {r}\n{d}");
        ddl.push(d);
    }
    assert!(ddl[0].contains("GENERATED ALWAYS AS IDENTITY (START WITH 100 INCREMENT BY 5)"), "{}", ddl[0]);
    assert!(ddl[5].contains("\nPARTITION BY RANGE (at);"), "{}", ddl[5]);
    assert!(ddl[5].contains("CREATE INDEX event_kind ON rustgrip_dump.event USING btree (kind)"), "{}", ddl[5]);
    assert!(
        ddl[6].contains("PARTITION OF \"rustgrip_dump\".\"event\"\nFOR VALUES FROM ('2025-01-01') TO ('2026-01-01')")
    );
    assert!(!ddl[6].contains("INDEX") && !ddl[6].contains("TRIGGER"), "they come with the parent: {}", ddl[6]);
    assert!(ddl[7].ends_with("TO ('2027-01-01')\nPARTITION BY LIST (kind);\n"), "{}", ddl[7]);
    assert!(ddl[10].contains("(\n    CONSTRAINT \"old\" CHECK"), "{}", ddl[10]);
    assert!(ddl[12].contains("INHERITS (\"rustgrip_dump\".\"base\")") && !ddl[12].contains("label"), "{}", ddl[12]);
    let before = snapshot(&src).await;

    let dir = std::env::temp_dir().join(format!("rustgrip-pgfull-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let dump = dir.join("dump.sql");
    src.dump_schema("rustgrip_dump", &dump.to_string_lossy(), true).await.unwrap();
    let text = std::fs::read_to_string(&dump).unwrap();
    println!("---- dump\n{text}");
    if let Some(e) = &ext {
        assert!(text.contains(&format!("CREATE EXTENSION IF NOT EXISTS \"{e}\" WITH SCHEMA \"public\";")));
    }
    assert!(text.contains(
        "CREATE SEQUENCE IF NOT EXISTS \"rustgrip_dump\".\"ticket\" START WITH 1000 INCREMENT BY 10 MAXVALUE 99999 CYCLE;"
    ));
    let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} not in the dump"));
    assert!(at("CREATE TYPE \"rustgrip_dump\".\"mood\"") < at("CREATE DOMAIN \"rustgrip_dump\".\"good_mood\""));
    assert!(at("CREATE DOMAIN \"rustgrip_dump\".\"positive\"") < at("CREATE TYPE \"rustgrip_dump\".\"price\""));
    assert!(at("FUNCTION rustgrip_dump.is_even") < at("CREATE TABLE \"rustgrip_dump\".\"item\""));
    assert!(at("INSERT INTO \"rustgrip_dump\".\"item\"") < at("CREATE TRIGGER item_stamp"));
    assert!(at("CREATE VIEW \"rustgrip_dump\".\"happy_items\"") < at("CREATE VIEW \"rustgrip_dump\".\"big_happy\""));
    assert!(
        at("CREATE VIEW \"rustgrip_dump\".\"big_happy\"")
            < at("CREATE MATERIALIZED VIEW \"rustgrip_dump\".\"a_mood_counts\"")
    );
    assert!(at("CREATE VIEW \"rustgrip_dump\".\"happy_items\"") < at("FUNCTION rustgrip_dump.happy_count"));
    assert!(!text.contains("INSERT INTO \"rustgrip_dump\".\"event\" "), "the partitioned table holds no rows itself");
    assert!(at("INSERT INTO \"rustgrip_dump\".\"secret\"") < at("ENABLE ROW LEVEL SECURITY"));
    assert!(at("OWNER TO \"rustgrip_dump_reader\"") < at("GRANT"), "owners come before the grants");
    assert!(text.contains("REVOKE ALL ON FUNCTION \"rustgrip_dump\".\"is_even\"(n integer) FROM PUBLIC;"));
    src.close().await;

    let target = open_db("rustgrip_dump_target").await.unwrap();
    for round in 0..2 {
        run(&target, &text).await;
        assert_eq!(snapshot(&target).await, before, "round {round}: same rows, the triggers didn't fire");
        for (r, d) in relations.iter().zip(&ddl) {
            assert_eq!(&target.table_ddl("rustgrip_dump", r).await.unwrap(), d, "{r} after restore {round}");
        }
        // Dumping the restored schema gives the same dump.
        let again = dir.join("again.sql");
        target.dump_schema("rustgrip_dump", &again.to_string_lossy(), true).await.unwrap();
        assert_eq!(dump_body(&again), dump_body(&dump), "round {round}");
    }
    // The triggers are there and work; sequences continue.
    let r = rows(&target, "INSERT INTO rustgrip_dump.item (qty) VALUES (8) RETURNING id, note, code").await;
    assert_eq!(r[0], [Value::from(115), Value::from(" [fired]"), Value::from("C-3")]);
    let r = rows(&target, "INSERT INTO rustgrip_dump.event (at) VALUES ('2026-05-05') RETURNING id, kind").await;
    assert_eq!(r[0], [Value::from(6), Value::from("none")]);
    let r = rows(&target, "SELECT nextval('rustgrip_dump.ticket'), nextval('rustgrip_dump.base_id_seq')").await;
    assert_eq!(r[0], [Value::from(1020), Value::from(4)]);

    // Structure only, over the restored schema.
    let empty = dir.join("empty.sql");
    target.dump_schema("rustgrip_dump", &empty.to_string_lossy(), false).await.unwrap();
    run(&target, &std::fs::read_to_string(&empty).unwrap()).await;
    assert_eq!(rows(&target, "SELECT count(*) FROM rustgrip_dump.event").await[0][0], Value::from(0));

    // A role the dump names that the server doesn't have: what's given to it is skipped.
    run(&admin, "DROP DATABASE rustgrip_dump_src WITH (FORCE)").await;
    run(&target, "DROP OWNED BY rustgrip_dump_gone").await;
    run(&admin, "DROP ROLE rustgrip_dump_gone").await;
    run(&target, &text).await;
    let me = rows(&target, "SELECT current_user::text").await[0][0].clone();
    let r = rows(&target, "SELECT pg_get_userbyid(relowner)::text, relacl::text FROM pg_class WHERE oid = 'rustgrip_dump.ticket'::regclass").await;
    assert_eq!(r[0][0], me, "the ticket sequence stays with the restoring user");
    let r = rows(&target, "SELECT relacl::text FROM pg_class WHERE oid = 'rustgrip_dump.secret'::regclass").await;
    let acl = r[0][0].as_str().unwrap().to_owned();
    assert!(acl.contains("rustgrip_dump_reader=ar/") && !acl.contains("gone"), "{acl}");
    let r = rows(
        &target,
        "SELECT policyname::text, roles::text FROM pg_policies WHERE schemaname = 'rustgrip_dump' ORDER BY 1",
    )
    .await;
    assert_eq!(
        r,
        [
            [Value::from("no_spam"), Value::from("{public}")],
            [Value::from("own_rows"), Value::from("{rustgrip_dump_reader}")],
        ],
        "gone_only was only for the missing role"
    );
    target.close().await;

    for db in ["rustgrip_dump_src", "rustgrip_dump_target"] {
        run(&admin, &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)")).await;
    }
    for role in ROLES {
        run(&admin, &format!("DROP ROLE IF EXISTS {role}")).await;
    }
    admin.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

const HOSTILE_SNAPSHOT: [&str; 6] = [
    "SELECT relname::text, pg_get_userbyid(relowner)::text, relacl::text, relrowsecurity FROM pg_class \
     WHERE relnamespace = 'rustgrip_roles'::regnamespace ORDER BY 1",
    "SELECT attname::text, attacl::text FROM pg_attribute WHERE attrelid = 'rustgrip_roles.keep'::regclass \
     AND attacl IS NOT NULL",
    "SELECT proacl::text FROM pg_proc WHERE pronamespace = 'rustgrip_roles'::regnamespace",
    "SELECT nspacl::text FROM pg_namespace WHERE nspname = 'rustgrip_roles'",
    "SELECT policyname::text, roles::text, qual FROM pg_policies WHERE schemaname = 'rustgrip_roles'",
    "SELECT count(*) FROM rustgrip_roles.keep",
];

async fn hostile_snapshot(s: &Session) -> Vec<Vec<Vec<Value>>> {
    let mut out = Vec::new();
    for q in HOSTILE_SNAPSHOT {
        out.push(rows(s, q).await);
    }
    out
}

/// A role name made to break out of the generated SQL: its owner, grants and policy restore as
/// they were, and nothing hidden in the name runs; without the role, they're skipped.
#[tokio::test]
async fn postgres_dump_of_a_hostile_role_name_restores_safely() {
    let Some(s) = open().await else { return };
    let role = "rustgrip_h'\"$$; DROP TABLE rustgrip_roles.keep; --";
    let q = format!("\"{}\"", role.replace('"', "\"\""));
    run(&s, &format!("DROP SCHEMA IF EXISTS rustgrip_roles CASCADE; DROP ROLE IF EXISTS {q}; CREATE ROLE {q}")).await;
    run(
        &s,
        &format!(
            "CREATE SCHEMA rustgrip_roles;
             CREATE TABLE rustgrip_roles.keep (id int, note text);
             INSERT INTO rustgrip_roles.keep VALUES (1, 'x');
             CREATE TABLE rustgrip_roles.theirs (id int);
             ALTER TABLE rustgrip_roles.theirs OWNER TO {q};
             GRANT SELECT ON rustgrip_roles.keep TO {q} WITH GRANT OPTION;
             GRANT UPDATE (note) ON rustgrip_roles.keep TO {q};
             CREATE FUNCTION rustgrip_roles.f() RETURNS int LANGUAGE sql AS 'SELECT 1';
             REVOKE ALL ON FUNCTION rustgrip_roles.f() FROM PUBLIC;
             GRANT EXECUTE ON FUNCTION rustgrip_roles.f() TO {q};
             GRANT USAGE ON SCHEMA rustgrip_roles TO {q};
             ALTER TABLE rustgrip_roles.keep ENABLE ROW LEVEL SECURITY;
             CREATE POLICY p ON rustgrip_roles.keep FOR SELECT TO {q} USING (id > 0);"
        ),
    )
    .await;
    let before = hostile_snapshot(&s).await;
    assert!(format!("{:?}", before[4]).contains("rustgrip_h"), "{:?}", before[4]);

    let dir = std::env::temp_dir().join(format!("rustgrip-pgrole-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let dump = dir.join("dump.sql");
    s.dump_schema("rustgrip_roles", &dump.to_string_lossy(), true).await.unwrap();
    let text = std::fs::read_to_string(&dump).unwrap();
    println!("---- dump\n{text}");
    run(&s, "DROP SCHEMA rustgrip_roles CASCADE").await;
    for round in 0..2 {
        run(&s, &text).await;
        assert_eq!(hostile_snapshot(&s).await, before, "round {round}");
    }

    // Without the role: the restore still runs, what was given to it is skipped.
    run(&s, &format!("DROP SCHEMA rustgrip_roles CASCADE; DROP ROLE {q}")).await;
    run(&s, &text).await;
    let me = rows(&s, "SELECT current_user::text").await[0][0].clone();
    let after = hostile_snapshot(&s).await;
    assert!(after[0].iter().all(|r| r[1] == me), "{:?}", after[0]);
    assert!(!format!("{after:?}").contains("rustgrip_h"), "{after:?}");
    assert_eq!(after[4], Vec::<Vec<Value>>::new(), "the policy was only for the missing role");
    assert_eq!(after[5][0][0], Value::from(1));
    run(&s, "DROP SCHEMA rustgrip_roles CASCADE").await;
    s.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

const PUB_SNAPSHOT: [&str; 2] = [
    "SELECT p.pubname::text, pg_get_userbyid(p.pubowner)::text, \
       concat_ws(',', p.pubinsert, p.pubupdate, p.pubdelete, p.pubtruncate, p.pubviaroot), \
       (SELECT string_agg(c.relname || ':' || coalesce(pg_get_expr(pr.prqual, pr.prrelid), '') || ':' \
          || coalesce(pr.prattrs::text, ''), ' ' ORDER BY c.relname) \
          FROM pg_publication_rel pr JOIN pg_class c ON c.oid = pr.prrelid WHERE pr.prpubid = p.oid), \
       (SELECT string_agg(n.nspname::text, ' ') FROM pg_publication_namespace pn \
          JOIN pg_namespace n ON n.oid = pn.pnnspid WHERE pn.pnpubid = p.oid) \
     FROM pg_publication p WHERE p.pubname LIKE 'rustgrip_pub%' ORDER BY 1",
    "SELECT pg_get_userbyid(d.defaclrole)::text, d.defaclobjtype::text, d.defaclacl::text \
     FROM pg_default_acl d JOIN pg_namespace n ON n.oid = d.defaclnamespace \
     WHERE n.nspname = 'rustgrip_pub' ORDER BY 1, 2",
];

async fn pub_snapshot(s: &Session) -> Vec<Vec<Vec<Value>>> {
    let mut out = Vec::new();
    for q in PUB_SNAPSHOT {
        out.push(rows(s, q).await);
    }
    out
}

#[tokio::test]
async fn postgres_dump_keeps_default_privileges_and_publications() {
    let Some(s) = open().await else { return };
    let version = rows(&s, "SELECT current_setting('server_version_num')::int").await[0][0].clone();
    if version.as_i64().unwrap_or(0) < 150000 {
        return;
    }
    let cleanup = "DROP SCHEMA IF EXISTS rustgrip_pub CASCADE;
        DROP PUBLICATION IF EXISTS rustgrip_pub_some, rustgrip_pub_schema, rustgrip_pub_other;
        DROP TABLE IF EXISTS public.rustgrip_pub_elsewhere;
        DROP ROLE IF EXISTS rustgrip_dp_app, rustgrip_dp_reader, rustgrip_dp_nopriv";
    run(&s, cleanup).await;
    run(
        &s,
        "CREATE ROLE rustgrip_dp_app; CREATE ROLE rustgrip_dp_reader; CREATE ROLE rustgrip_dp_nopriv;
         CREATE SCHEMA rustgrip_pub;
         CREATE TABLE rustgrip_pub.a (id int PRIMARY KEY, v int, note text);
         CREATE TABLE rustgrip_pub.b (id int PRIMARY KEY);
         CREATE TABLE public.rustgrip_pub_elsewhere (id int PRIMARY KEY);
         ALTER DEFAULT PRIVILEGES FOR ROLE rustgrip_dp_app IN SCHEMA rustgrip_pub GRANT SELECT ON TABLES TO rustgrip_dp_reader;
         ALTER DEFAULT PRIVILEGES FOR ROLE rustgrip_dp_app IN SCHEMA rustgrip_pub GRANT USAGE ON SEQUENCES TO PUBLIC;
         ALTER DEFAULT PRIVILEGES FOR ROLE rustgrip_dp_app IN SCHEMA rustgrip_pub GRANT EXECUTE ON FUNCTIONS TO rustgrip_dp_reader;
         ALTER DEFAULT PRIVILEGES FOR ROLE postgres IN SCHEMA rustgrip_pub GRANT ALL ON TABLES TO rustgrip_dp_reader WITH GRANT OPTION;
         ALTER DEFAULT PRIVILEGES FOR ROLE postgres IN SCHEMA rustgrip_pub GRANT USAGE ON TYPES TO rustgrip_dp_reader;
         CREATE PUBLICATION rustgrip_pub_some FOR TABLE rustgrip_pub.a (id, v) WHERE (v > 0), rustgrip_pub.b
           WITH (publish = 'insert, update');
         CREATE PUBLICATION rustgrip_pub_schema FOR TABLES IN SCHEMA rustgrip_pub WITH (publish_via_partition_root = true);
         CREATE PUBLICATION rustgrip_pub_other FOR TABLE rustgrip_pub.a, public.rustgrip_pub_elsewhere;",
    )
    .await;
    let before = pub_snapshot(&s).await;
    assert_eq!(before[0].len(), 3, "{:?}", before[0]);
    assert_eq!(before[1].len(), 5, "{:?}", before[1]);

    let dir = std::env::temp_dir().join(format!("rustgrip-pgpub-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let dump = dir.join("dump.sql");
    s.dump_schema("rustgrip_pub", &dump.to_string_lossy(), true).await.unwrap();
    let text = std::fs::read_to_string(&dump).unwrap();
    println!("---- dump\n{text}");
    assert!(text.contains("rustgrip_pub_some") && text.contains("rustgrip_pub_schema"));
    assert!(!text.contains("rustgrip_pub_other"), "a publication naming another schema's table is left out");

    // Created again where missing (round 0), set again where it exists (round 1).
    let other = |snap: &Vec<Vec<Vec<Value>>>| snap[0].iter().find(|r| r[0] == "rustgrip_pub_other").cloned();
    let without_other = |mut snap: Vec<Vec<Vec<Value>>>| {
        snap[0].retain(|r| r[0] != "rustgrip_pub_other");
        snap
    };
    run(&s, "DROP SCHEMA rustgrip_pub CASCADE; DROP PUBLICATION rustgrip_pub_some, rustgrip_pub_schema").await;
    for round in 0..2 {
        run(&s, &text).await;
        let after = pub_snapshot(&s).await;
        assert_eq!(without_other(after.clone()), without_other(before.clone()), "round {round}");
        assert!(other(&after).is_some(), "the other publication is untouched");
    }

    // A role missing on the server: its default privileges are skipped, the others restored.
    run(&s, "DROP SCHEMA rustgrip_pub CASCADE; DROP ROLE rustgrip_dp_reader").await;
    run(&s, &text).await;
    let after = pub_snapshot(&s).await;
    assert!(!format!("{:?}", after[1]).contains("rustgrip_dp_reader"), "{:?}", after[1]);
    assert_eq!(after[1].len(), 1, "only the sequences' PUBLIC USAGE is left: {:?}", after[1]);

    // A user without the right to create publications: a warning, the rest goes on.
    let publications: Vec<&str> = text.lines().filter(|l| l.contains("pg_catalog.pg_publication WHERE")).collect();
    assert_eq!(publications.len(), 2);
    run(&s, "DROP PUBLICATION rustgrip_pub_some, rustgrip_pub_schema").await;
    run(&s, &format!("SET ROLE rustgrip_dp_nopriv; {} RESET ROLE", publications.join("\n"))).await;
    assert_eq!(pub_snapshot(&s).await[0].len(), 1, "only the other publication");

    run(&s, cleanup).await;
    s.close().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn postgres_explain() {
    let Some(admin) = open().await else { return };
    run(&admin, "DROP DATABASE IF EXISTS rustgrip_explain_live WITH (FORCE)").await;
    run(&admin, "CREATE DATABASE rustgrip_explain_live").await;
    let s = open_db("rustgrip_explain_live").await.unwrap();
    run(
        &s,
        "CREATE SCHEMA app;
         CREATE TABLE app.users (id int PRIMARY KEY, email text);
         CREATE SEQUENCE app.seq;
         INSERT INTO app.users SELECT g, 'u' || g FROM generate_series(1, 500) g;
         ANALYZE app.users;",
    )
    .await;
    async fn count(s: &Session) -> Value {
        rows(s, "SELECT count(*) FROM app.users").await[0][0].clone()
    }
    // SAVEPOINT fails outside a transaction block.
    async fn outside(s: &Session) -> bool {
        s.execute("SAVEPOINT probe".into(), None).await.error.is_some_and(|e| e.contains("transaction block"))
    }
    let plan = |out: &super::explain::ExplainOutput| -> serde_json::Value {
        serde_json::from_str::<serde_json::Value>(&out.raw).unwrap()[0]["Plan"].clone()
    };

    // The console's schema applies (search_path), plain EXPLAIN doesn't run anything.
    let out = s.explain("SELECT * FROM users WHERE id = 3;".into(), Some("app".into()), false).await.unwrap();
    assert_eq!(out.format, "postgres-json");
    assert!(!out.analyzed && !out.rolled_back);
    assert_eq!(out.query, "EXPLAIN (FORMAT JSON) SELECT * FROM users WHERE id = 3");
    assert_eq!(plan(&out)["Index Name"], "users_pkey");
    assert!(out.raw.contains("\n"), "the server's own (indented) text: {}", out.raw);

    // ANALYZE of a DELETE: it runs (actual rows), in a transaction rolled back.
    let out = s.explain("DELETE FROM app.users WHERE id <= 100".into(), None, true).await.unwrap();
    assert!(out.analyzed && out.rolled_back);
    assert_eq!(plan(&out)["Node Type"], "ModifyTable");
    assert_eq!(plan(&out)["Plans"][0]["Actual Rows"], 100);
    assert_eq!(count(&s).await, Value::from(500), "nothing was deleted");
    assert!(outside(&s).await, "no transaction left open");
    // Data-modifying CTE too.
    s.explain("WITH d AS (DELETE FROM app.users RETURNING id) SELECT count(*) FROM d".into(), None, true)
        .await
        .unwrap();
    assert_eq!(count(&s).await, Value::from(500));

    // Inside the user's transaction: a savepoint, the transaction goes on with its own changes.
    run(&s, "BEGIN; INSERT INTO app.users VALUES (1000, 'mine')").await;
    s.explain("DELETE FROM app.users".into(), None, true).await.unwrap();
    assert_eq!(count(&s).await, Value::from(501), "the transaction's insert is kept, the DELETE undone");
    // A statement failing under ANALYZE doesn't abort the user's transaction.
    let e = s.explain("SELECT 1 / (id - id) FROM app.users".into(), None, true).await.unwrap_err();
    assert!(e.to_string().contains("division by zero"), "{e}");
    assert_eq!(count(&s).await, Value::from(501));
    run(&s, "ROLLBACK").await;
    assert_eq!(count(&s).await, Value::from(500));

    // Errors, and never more than one statement.
    assert!(s.explain("BEGIN".into(), None, false).await.is_err());
    assert!(s.explain("SELECT * FROM nope".into(), None, true).await.is_err());
    let e = s.explain("SELECT 1; DELETE FROM app.users".into(), None, false).await.unwrap_err();
    assert_eq!(e.to_string(), super::explain::SEVERAL);
    assert_eq!(count(&s).await, Value::from(500));
    assert!(outside(&s).await, "a failed ANALYZE leaves no transaction open");

    s.close().await;
    run(&admin, "DROP DATABASE rustgrip_explain_live WITH (FORCE)").await;
}

/// Query parameters (see params.rs): values sent as text, cast by the server to the type it
/// infers for each placeholder, on the console's own connection (temp tables, search_path).
#[tokio::test]
async fn postgres_query_parameters() {
    let _one_at_a_time = PARAMS_SCHEMA.lock().await;
    use super::params::{BoundStatement, tests::bound};
    let Some(s) = open().await else { return };
    run(
        &s,
        "DROP SCHEMA IF EXISTS rustgrip_params_test CASCADE;
         CREATE SCHEMA rustgrip_params_test;
         CREATE TYPE rustgrip_params_test.mood AS ENUM ('sad', 'ok', 'happy');
         CREATE TABLE rustgrip_params_test.t (
           id int PRIMARY KEY, label text, price numeric(8,2), day date, flag boolean,
           at timestamptz, doc jsonb, mood rustgrip_params_test.mood, tags int[]
         );",
    )
    .await;
    let exec = |b: Vec<BoundStatement>| s.execute_with(String::new(), Some(b), Some("rustgrip_params_test".into()));
    let ins = ["INSERT INTO t VALUES (", ", ", ", ", ", ", ", ", ", ", ", ", ", ", ", ", ")"];
    let r = exec(vec![
        bound(
            &ins,
            &[
                Some("1"),
                Some("it's"),
                Some("12.50"),
                Some("2024-03-01"),
                Some("true"),
                Some("2024-03-01 10:00+00"),
                Some(r#"{"k": 1}"#),
                Some("happy"),
                Some("{1,2}"),
            ],
        ),
        bound(
            &ins,
            &[Some("2"), None, Some("3"), Some("2024-04-01"), Some("f"), None, Some("[]"), Some("sad"), Some("{}")],
        ),
    ])
    .await;
    assert_eq!(r.error, None);
    assert_eq!(r.results.iter().map(|x| x.rows_affected).collect::<Vec<_>>(), [1, 1]);

    let one = |b: BoundStatement| {
        let exec = &exec;
        async move {
            let r = exec(vec![b]).await;
            assert_eq!(r.error, None);
            r.results.into_iter().next().unwrap().rows
        }
    };
    // Each type from its text; the same placeholder twice; NULL stays NULL.
    assert_eq!(
        one(bound(&["SELECT label FROM t WHERE id = ", ""], &[Some("1")])).await,
        vec![vec![Value::from("it's")]]
    );
    assert_eq!(
        one(bound(&["SELECT id FROM t WHERE price > ", " ORDER BY id"], &[Some("5")])).await,
        vec![vec![Value::from(1)]]
    );
    assert_eq!(
        one(bound(&["SELECT id FROM t WHERE day >= ", ""], &[Some("2024-03-15")])).await,
        vec![vec![Value::from(2)]]
    );
    assert_eq!(one(bound(&["SELECT id FROM t WHERE mood = ", ""], &[Some("happy")])).await, vec![vec![Value::from(1)]]);
    assert_eq!(
        one(bound(&["SELECT id FROM t WHERE id = ANY(", ") ORDER BY id"], &[Some("{2,3}")])).await,
        vec![vec![Value::from(2)]]
    );
    assert_eq!(one(bound(&["SELECT id FROM t WHERE flag = ", ""], &[Some("yes")])).await, vec![vec![Value::from(1)]]);
    assert_eq!(
        one(bound(&["SELECT id FROM t WHERE at < ", ""], &[Some("2024-03-02")])).await,
        vec![vec![Value::from(1)]]
    );
    assert_eq!(one(bound(&["SELECT id FROM t ORDER BY id LIMIT ", ""], &[Some("1")])).await.len(), 1);
    assert_eq!(
        one(bound(&["SELECT id FROM t WHERE label IS NOT DISTINCT FROM ", ""], &[None])).await,
        vec![vec![Value::from(2)]]
    );
    let twice = BoundStatement {
        parts: vec!["SELECT ".into(), " || '-' || ".into(), "".into()],
        slots: vec![1, 1],
        values: vec![Some("ab".into())],
    };
    assert_eq!(one(twice).await, vec![vec![Value::from("ab-ab")]]);
    // Nothing to infer from: text.
    assert_eq!(one(bound(&["SELECT ", ""], &[Some("x")])).await, vec![vec![Value::from("x")]]);
    // jsonb's ? operator next to a parameter.
    assert_eq!(
        one(bound(&["SELECT doc ? 'k' FROM t WHERE id = ", ""], &[Some("1")])).await,
        vec![vec![Value::Bool(true)]]
    );
    // A value is never SQL.
    assert_eq!(
        one(bound(&["SELECT count(*) FROM t WHERE label = ", ""], &[Some("x' OR '1'='1")])).await,
        vec![vec![Value::from(0)]]
    );
    // Dollar quotes in a value: another tag. A NUL: refused (Postgres text can't hold it).
    assert_eq!(
        one(bound(&["SELECT ", "::text"], &[Some("a $v$ b $v1$ c $v")])).await,
        vec![vec![Value::from("a $v$ b $v1$ c $v")]]
    );
    let r = exec(vec![bound(&["SELECT ", ""], &[Some("a\0b")])]).await;
    assert_eq!(r.error.as_deref(), Some(super::params::PG_NUL));
    // A value the type refuses: the server's error.
    let r = exec(vec![bound(&["SELECT * FROM t WHERE id = ", ""], &[Some("abc")])]).await;
    assert!(r.error.as_deref().unwrap_or_default().contains("invalid input syntax"), "{:?}", r.error);

    // The console's session: a temp table, a transaction.
    run(&s, "CREATE TEMP TABLE scratch (n int); BEGIN; INSERT INTO scratch VALUES (5)").await;
    assert_eq!(one(bound(&["SELECT n FROM scratch WHERE n = ", ""], &[Some("5")])).await, vec![vec![Value::from(5)]]);
    run(&s, "ROLLBACK").await;

    // Explain, and Analyze rolled back.
    let plan = s
        .explain_with(
            String::new(),
            Some(bound(&["SELECT * FROM t WHERE id = ", ""], &[Some("1")])),
            Some("rustgrip_params_test".into()),
            false,
        )
        .await
        .unwrap();
    assert!(plan.query.contains("CAST($v$1$v$ AS integer)"), "{}", plan.query);
    assert!(plan.raw.contains("\"Plan\""), "{}", plan.raw);
    let analyzed = s
        .explain_with(String::new(), Some(bound(&["DELETE FROM t WHERE id = ", ""], &[Some("1")])), None, true)
        .await
        .unwrap();
    assert!(analyzed.rolled_back);
    assert_eq!(rows(&s, "SELECT count(*) FROM rustgrip_params_test.t").await[0][0], Value::from(2));
    run(&s, "DROP SCHEMA rustgrip_params_test CASCADE").await;
    s.close().await;
}

/// Values bound to char(n) and bit(n) keep their length (the type is cast to without one).
/// Rows read with parameters come as text, as without: every type reads the same. Nothing stays
/// prepared on the console's connection: a changed table, `DISCARD ALL`.
#[tokio::test]
async fn postgres_query_parameters_types_and_text_results() {
    let _one_at_a_time = PARAMS_SCHEMA.lock().await;
    use super::params::{BoundStatement, tests::bound};
    let Some(s) = open().await else { return };
    run(
        &s,
        "DROP SCHEMA IF EXISTS rustgrip_params_test CASCADE;
         CREATE SCHEMA rustgrip_params_test;
         CREATE TABLE rustgrip_params_test.t (
           id int PRIMARY KEY, code char(3), bits bit(3), vb varbit(8), vc varchar(5), codes char(2)[],
           created_at timestamptz, ip inet, price money, tz timetz, pt point, num numeric(6,2), t3 time(0)
         );
         INSERT INTO rustgrip_params_test.t VALUES
           (1, 'ABC', B'101', B'11', 'abcde', '{ab,cd}', now() - interval '1 day 2 hours', '10.0.0.1', 12.5,
            '10:00:00+02', '(1,2)', 1.25, '10:00:01');",
    )
    .await;
    let ns = Some("rustgrip_params_test".to_owned());
    let exec = |b: Vec<BoundStatement>| s.execute_with(String::new(), Some(b), ns.clone());
    let one = |b: BoundStatement| {
        let exec = &exec;
        async move {
            let r = exec(vec![b]).await;
            assert_eq!(r.error, None);
            r.results.into_iter().next().unwrap().rows
        }
    };
    let id = || vec![vec![Value::from(1)]];
    for (sql, v) in [
        ("SELECT id FROM t WHERE code = ", "ABC"),
        ("SELECT id FROM t WHERE bits = ", "101"),
        ("SELECT id FROM t WHERE vb = ", "11"),
        ("SELECT id FROM t WHERE vc = ", "abcde"),
        ("SELECT id FROM t WHERE codes = ", "{ab,cd}"),
        ("SELECT id FROM t WHERE num = ", "1.25"),
        ("SELECT id FROM t WHERE t3 = ", "10:00:01"),
    ] {
        assert_eq!(one(bound(&[sql, ""], &[Some(v)])).await, id(), "{sql}{v}");
    }
    let r =
        exec(vec![bound(&["UPDATE t SET code = ", ", bits = ", " WHERE id = 1"], &[Some("XYZ"), Some("011")])]).await;
    assert_eq!(r.error, None);
    assert_eq!(
        rows(&s, "SELECT code, bits::text FROM rustgrip_params_test.t").await,
        vec![vec![Value::from("XYZ"), Value::from("011")]]
    );

    // Every type reads as without parameters.
    let cols = "now() - created_at > interval '1 day', ip, price, tz, pt, code, bits, vb, codes, num, t3";
    let plain = rows(&s, &format!("SELECT {cols} FROM rustgrip_params_test.t WHERE id = 1")).await;
    let with = one(bound(&[&format!("SELECT {cols} FROM t WHERE id = "), ""], &[Some("1")])).await;
    assert_eq!(with, plain);
    assert_eq!(with[0][1], Value::from("10.0.0.1"));
    let interval = one(bound(&["SELECT interval '1 day 2 hours' + ", "::interval"], &[Some("0")])).await;
    assert_eq!(interval, vec![vec![Value::from("1 day 02:00:00")]]);

    // A changed table, DISCARD ALL: read as they now are.
    let select = || bound(&["SELECT * FROM rustgrip_params_test.t WHERE id = ", ""], &[Some("1")]);
    assert_eq!(exec(vec![select()]).await.results[0].columns.len(), 13);
    run(&s, "ALTER TABLE rustgrip_params_test.t ADD COLUMN c int DEFAULT 7").await;
    let r = exec(vec![select()]).await;
    assert_eq!(r.error, None);
    assert_eq!(r.results[0].columns.len(), 14);
    run(&s, "DISCARD ALL").await;
    let r = exec(vec![select()]).await;
    assert_eq!(r.error, None);
    assert_eq!(r.results[0].rows[0][13], Value::from(7));
    run(&s, "DROP SCHEMA rustgrip_params_test CASCADE").await;
    s.close().await;
}
