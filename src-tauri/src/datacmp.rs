//! Data compare: the rows of two tables, matched on a key, and the SQL that brings the target's
//! rows to the source's.
//!
//! Both sides are read ordered by the key, each by its own task on its own connection, and
//! merged as they come (a merge join), so a table of any size goes through in constant memory:
//! only the differing rows are kept, up to a cap per category (the counts stay exact). The
//! order has to be the same on both sides and match [`cmp_key`]: text keys are sorted by their
//! bytes (`COLLATE "C"`, `CAST(.. AS BINARY)`, `COLLATE BINARY`), and a side whose keys don't
//! come strictly increasing (another order, or a key that isn't unique) stops the comparison
//! with an error rather than giving a wrong answer. A key column of another kind on each side (a
//! date against TEXT, a uuid against `binary(16)`) is read on the untyped side as the typed
//! side's kind ([`key_norm`]); if those values then don't come in order, the same check refuses.
//! Child module of `db`, so it reaches the sessions' pools.

use std::collections::HashMap;
use std::io::Write as _;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, OnceLock};

use tokio::sync::{mpsc, watch};

use super::*;

/// Differing rows kept per category when the request doesn't say.
const DEFAULT_CAP: usize = 10_000;
/// Rows a reader sends to the merge at a time.
const BATCH: usize = 256;
/// Rows per page when both sides are read through the same remote sqlite3 process.
const REMOTE_PAGE: usize = 5_000;

// ---- values ----------------------------------------------------------------------------------

/// A value read for comparison: exact, typed as the driver gives it.
#[derive(Debug, Clone, PartialEq)]
pub enum V {
    Null,
    Int(i128),
    Dec(Decimal),
    /// An exact number `Decimal` can't hold (more than 28 digits), as written: `-123.4500`.
    Big(String),
    F64(f64),
    /// Single precision (`real`, MySQL `FLOAT`): compared at that precision.
    F32(f32),
    Bool(bool),
    Text(String),
    Bytes(Vec<u8>),
    Date(NaiveDate),
    Time(NaiveTime),
    Ts(NaiveDateTime),
    TsTz(DateTime<Utc>),
    Json(Value),
    Uuid(uuid::Uuid),
}

fn exact(v: &V) -> Option<Decimal> {
    match v {
        V::Int(n) => Decimal::try_from_i128_with_scale(*n, 0).ok(),
        V::Dec(d) => Some(*d),
        V::Bool(b) => Some(Decimal::from(*b as i64)),
        _ => None,
    }
}

fn approx(v: &V) -> Option<f64> {
    use rust_decimal::prelude::ToPrimitive;
    match v {
        V::F64(f) => Some(*f),
        V::F32(f) => Some(*f as f64),
        V::Int(n) => Some(*n as f64),
        V::Dec(d) => d.to_f64(),
        V::Big(s) => s.parse().ok(),
        V::Bool(b) => Some(*b as i64 as f64),
        _ => None,
    }
}

fn is_number(v: &V) -> bool {
    matches!(v, V::Int(_) | V::Dec(_) | V::Big(_) | V::F64(_) | V::F32(_) | V::Bool(_))
}

fn is_float(v: &V) -> bool {
    matches!(v, V::F64(_) | V::F32(_))
}

/// A decimal number written in full (`-0012.3400`): whether it is negative, its integer digits
/// without leading zeros and its fraction digits without trailing zeros. `None` for anything else
/// (exponents, `NaN`...).
fn big_parts(s: &str) -> Option<(bool, &str, &str)> {
    let s = s.trim();
    let (neg, body) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    if (int.is_empty() && frac.is_empty()) || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (int, frac) = (int.trim_start_matches('0'), frac.trim_end_matches('0'));
    Some((neg && !(int.is_empty() && frac.is_empty()), int, frac))
}

/// Two decimal numbers written in full, compared exactly whatever their number of digits.
fn big_cmp(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let ((na, ia, fa), (nb, ib, fb)) = (big_parts(a)?, big_parts(b)?);
    if na != nb {
        return Some(if na { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater });
    }
    let magnitude = ia.len().cmp(&ib.len()).then_with(|| ia.cmp(ib)).then_with(|| fa.cmp(fb));
    Some(if na { magnitude.reverse() } else { magnitude })
}

/// An exact number written in full.
fn exact_text(v: &V) -> Option<String> {
    match v {
        V::Int(n) => Some(n.to_string()),
        V::Dec(d) => Some(d.to_string()),
        V::Big(s) => Some(s.clone()),
        V::Bool(b) => Some((*b as u8).to_string()),
        _ => None,
    }
}

/// Exact numbers in order, `Big` ones included.
fn exact_cmp(a: &V, b: &V) -> Option<std::cmp::Ordering> {
    match (exact(a), exact(b)) {
        (Some(x), Some(y)) => Some(x.cmp(&y)),
        _ => big_cmp(&exact_text(a)?, &exact_text(b)?),
    }
}

/// A numeric as Postgres or MySQL write it, beyond what `Decimal` holds: its digits in full, or
/// `NaN` / `Infinity` / `-Infinity` (Postgres) as floats, which sort the same way.
fn numeric_text(s: &str) -> Option<V> {
    let t = s.trim();
    match t {
        "NaN" => Some(V::F64(f64::NAN)),
        "Infinity" => Some(V::F64(f64::INFINITY)),
        "-Infinity" => Some(V::F64(f64::NEG_INFINITY)),
        _ => big_parts(t).map(|_| V::Big(t.to_owned())),
    }
}

/// A number written as text (SQLite's loose typing, a numeric read as text): its value.
fn text_number(s: &str) -> Option<V> {
    let s = s.trim();
    if let Ok(n) = s.parse::<i128>() {
        return Some(V::Int(n));
    }
    if let Ok(d) = Decimal::from_str_exact(s) {
        return Some(V::Dec(d));
    }
    if big_parts(s).is_some() {
        return Some(V::Big(s.to_owned()));
    }
    if let Ok(d) = Decimal::from_scientific(s) {
        return Some(V::Dec(d));
    }
    s.parse::<f64>().ok().map(V::F64)
}

fn feq(a: f64, b: f64) -> bool {
    a == b || (a.is_nan() && b.is_nan())
}

fn num_eq(a: &V, b: &V) -> bool {
    if matches!(a, V::F32(_)) || matches!(b, V::F32(_)) {
        let (Some(x), Some(y)) = (approx(a), approx(b)) else { return false };
        return feq(x as f32 as f64, y as f32 as f64);
    }
    if matches!(a, V::F64(_)) || matches!(b, V::F64(_)) {
        let (Some(x), Some(y)) = (approx(a), approx(b)) else { return false };
        return feq(x, y);
    }
    exact_cmp(a, b).is_some_and(|o| o.is_eq())
}

/// A date and time, for comparisons between temporal types (and text holding one).
/// Timestamps with a zone count as their UTC time; a date is its midnight.
fn instant(v: &V) -> Option<NaiveDateTime> {
    match v {
        V::Ts(t) => Some(*t),
        V::TsTz(t) => Some(t.naive_utc()),
        V::Date(d) => d.and_hms_opt(0, 0, 0),
        V::Text(s) => parse_instant(s),
        _ => None,
    }
}

fn parse_instant(s: &str) -> Option<NaiveDateTime> {
    let s = s.trim();
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(t.naive_utc());
    }
    for f in ["%Y-%m-%d %H:%M:%S%.f%#z", "%Y-%m-%dT%H:%M:%S%.f%#z"] {
        if let Ok(t) = DateTime::parse_from_str(s, f) {
            return Some(t.naive_utc());
        }
    }
    for f in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M"] {
        if let Ok(t) = NaiveDateTime::parse_from_str(s, f) {
            return Some(t);
        }
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0))
}

fn time_of(v: &V) -> Option<NaiveTime> {
    match v {
        V::Time(t) => Some(*t),
        V::Text(s) => NaiveTime::parse_from_str(s.trim(), "%H:%M:%S%.f").ok(),
        _ => None,
    }
}

fn is_temporal(v: &V) -> bool {
    matches!(v, V::Date(_) | V::Ts(_) | V::TsTz(_))
}

/// JSON documents: objects regardless of their keys' order, numbers by value.
fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(i), Some(j)) => i == j,
            _ => match (x.as_u64(), y.as_u64()) {
                (Some(i), Some(j)) => i == j,
                _ => x.as_f64() == y.as_f64(),
            },
        },
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(a, b)| json_eq(a, b)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| json_eq(v, w)))
        }
        _ => a == b,
    }
}

/// Whether two values are the same data. NULL only equals NULL (not `''`), numbers compare by
/// value across integer, decimal and float types (floats at the precision of the less precise
/// side), text equals a blob of its UTF-8 bytes, a timestamp with a zone equals the same UTC
/// time without one, JSON compares as documents, and text holding a number, a date or JSON
/// equals that value (SQLite stores them as text).
pub fn same(a: &V, b: &V) -> bool {
    match (a, b) {
        (V::Null, V::Null) => true,
        (V::Null, _) | (_, V::Null) => false,
        (x, y) if is_number(x) && is_number(y) => num_eq(x, y),
        (V::Text(s), n) | (n, V::Text(s)) if is_number(n) => text_number(s).is_some_and(|t| num_eq(&t, n)),
        (V::Text(x), V::Text(y)) => x == y,
        (V::Bytes(x), V::Bytes(y)) => x == y,
        (V::Text(s), V::Bytes(b)) | (V::Bytes(b), V::Text(s)) => s.as_bytes() == b.as_slice(),
        (V::Json(x), V::Json(y)) => json_eq(x, y),
        (V::Json(j), V::Text(s)) | (V::Text(s), V::Json(j)) => {
            serde_json::from_str::<Value>(s).is_ok_and(|p| json_eq(j, &p))
        }
        (V::Uuid(x), V::Uuid(y)) => x == y,
        (V::Uuid(u), V::Text(s)) | (V::Text(s), V::Uuid(u)) => uuid::Uuid::parse_str(s.trim()).is_ok_and(|p| p == *u),
        // A uuid stored as `binary(16)`, or as the bytes of its text.
        (V::Uuid(u), V::Bytes(b)) | (V::Bytes(b), V::Uuid(u)) => {
            b.as_slice() == u.as_bytes()
                || std::str::from_utf8(b).is_ok_and(|s| uuid::Uuid::parse_str(s.trim()).is_ok_and(|p| p == *u))
        }
        (V::Time(_), _) | (_, V::Time(_)) => matches!((time_of(a), time_of(b)), (Some(x), Some(y)) if x == y),
        (x, y) if is_temporal(x) || is_temporal(y) => matches!((instant(x), instant(y)), (Some(i), Some(j)) if i == j),
        _ => false,
    }
}

/// Sort class, as SQLite orders mixed values: NULL, numbers, dates, text, blobs.
fn class(v: &V) -> u8 {
    match v {
        V::Null => 0,
        V::Int(_) | V::Dec(_) | V::Big(_) | V::F64(_) | V::F32(_) | V::Bool(_) => 1,
        V::Date(_) | V::Ts(_) | V::TsTz(_) | V::Time(_) => 2,
        V::Text(_) | V::Uuid(_) | V::Json(_) => 3,
        V::Bytes(_) => 4,
    }
}

fn text_of(v: &V) -> String {
    match v {
        V::Text(s) => s.clone(),
        V::Uuid(u) => u.to_string(),
        V::Json(j) => j.to_string(),
        _ => String::new(),
    }
}

/// The order both sides are read in: the order the `ORDER BY` of [`Plan::select`] gives.
pub fn cmp_key(a: &V, b: &V) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (ca, cb) = (class(a), class(b));
    if ca != cb {
        return ca.cmp(&cb);
    }
    match ca {
        0 => Ordering::Equal,
        1 => num_cmp(a, b),
        2 => match (a, b) {
            (V::Time(x), V::Time(y)) => x.cmp(y),
            _ => instant(a).cmp(&instant(b)),
        },
        3 => text_of(a).as_bytes().cmp(text_of(b).as_bytes()),
        _ => match (a, b) {
            (V::Bytes(x), V::Bytes(y)) => x.cmp(y),
            _ => Ordering::Equal,
        },
    }
}

/// Numbers as Postgres sorts them: `-Infinity`, the finite ones, `Infinity`, then `NaN`.
fn num_cmp(a: &V, b: &V) -> std::cmp::Ordering {
    let rank = |v: &V| match approx(v) {
        Some(f) if is_float(v) && f.is_nan() => 3,
        Some(f) if is_float(v) && f == f64::INFINITY => 2,
        Some(f) if is_float(v) && f == f64::NEG_INFINITY => 0,
        _ => 1,
    };
    let (ra, rb) = (rank(a), rank(b));
    if ra != 1 || rb != 1 {
        return ra.cmp(&rb);
    }
    if !is_float(a)
        && !is_float(b)
        && let Some(o) = exact_cmp(a, b)
    {
        return o;
    }
    approx(a).unwrap_or(f64::NAN).total_cmp(&approx(b).unwrap_or(f64::NAN))
}

fn cmp_keys(a: &[V], b: &[V]) -> std::cmp::Ordering {
    a.iter().zip(b).map(|(x, y)| cmp_key(x, y)).find(|o| o.is_ne()).unwrap_or(std::cmp::Ordering::Equal)
}

/// What a key column holds, from its type, to match keys of two columns of different kinds.
#[derive(Clone, Copy, PartialEq, Debug)]
enum KeyKind {
    Number,
    /// Dates and timestamps.
    Temporal,
    Time,
    Uuid,
    Bytes,
    Text,
    /// SQLite without a clear affinity (`DATE`, `BLOB`, no type): whatever the values are.
    Loose,
    Other,
}

/// The kind of a key column of type `ty` (lower case), as the side's SELECT reads it.
fn key_kind(d: Dialect, ty: &str) -> KeyKind {
    use KeyKind::*;
    match d {
        Dialect::Postgres if pg_array(ty) => Text,
        Dialect::Postgres => match ty {
            "smallint" | "integer" | "bigint" | "real" | "double precision" | "boolean" => Number,
            _ if ty.starts_with("numeric") => Number,
            "date" => Temporal,
            _ if ty.starts_with("timestamp") => Temporal,
            _ if ty.starts_with("time") && ty.ends_with("without time zone") => Time,
            "uuid" => Uuid,
            "bytea" => Bytes,
            "json" | "jsonb" => Other,
            // Read as text: text types, and the others' input syntax.
            _ => Text,
        },
        Dialect::MySql => match ty {
            "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "decimal" | "float" | "double" => {
                Number
            }
            "date" | "datetime" | "timestamp" => Temporal,
            "time" => Time,
            "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" => Bytes,
            _ if my_text_like(ty) => Text,
            _ => Other,
        },
        // SQLite's affinity rules: only INTEGER, REAL and TEXT affinities say what the values are.
        Dialect::Sqlite if ty.contains("int") => Number,
        Dialect::Sqlite if ty.contains("char") || ty.contains("clob") || ty.contains("text") => Text,
        Dialect::Sqlite if ty.contains("real") || ty.contains("floa") || ty.contains("doub") => Number,
        Dialect::Sqlite => Loose,
    }
}

/// What the keys of a side of kind `own` are turned into to be matched with the other side's,
/// of kind `other`: the text side takes the typed side's kind (as [`same`] reads text), a binary
/// uuid becomes a uuid. Both sides must then still come in that order, which the readers check.
fn key_norm(own: KeyKind, other: KeyKind) -> Option<KeyKind> {
    use KeyKind::*;
    match (own, other) {
        _ if own == other => None,
        (Text | Loose, Number | Temporal | Time | Uuid | Bytes) => Some(other),
        (Bytes, Uuid) => Some(Uuid),
        _ => None,
    }
}

/// A key value as the other side's kind, when it reads as one; else as it is.
fn norm_key(v: &V, to: KeyKind) -> V {
    let out = match (to, v) {
        (KeyKind::Number, V::Text(s)) => text_number(s),
        (KeyKind::Temporal, V::Text(s)) => parse_instant(s).map(V::Ts),
        (KeyKind::Time, V::Text(_)) => time_of(v).map(V::Time),
        (KeyKind::Uuid, V::Text(s)) => uuid::Uuid::parse_str(s.trim()).ok().map(V::Uuid),
        (KeyKind::Uuid, V::Bytes(b)) => uuid::Uuid::from_slice(b).ok().map(V::Uuid),
        (KeyKind::Bytes, V::Text(s)) => Some(V::Bytes(s.as_bytes().to_vec())),
        _ => None,
    };
    out.unwrap_or_else(|| v.clone())
}

/// The value as the grid shows it (see `sqlite_cell` and co.).
pub fn display(v: &V) -> Value {
    match v {
        V::Null => Value::Null,
        V::Int(n) => int(*n),
        V::Dec(d) => Value::String(d.to_string()),
        V::Big(s) => Value::String(s.clone()),
        V::F64(f) if f.is_infinite() => Value::String(if *f > 0.0 { "Infinity" } else { "-Infinity" }.into()),
        V::F64(f) => float(*f),
        V::F32(f) => serde_json::from_str::<Value>(&f.to_string()).unwrap_or_else(|_| float(*f as f64)),
        V::Bool(b) => Value::Bool(*b),
        V::Text(s) => Value::String(s.clone()),
        V::Bytes(b) => blob(b.clone()),
        V::Date(d) => Value::String(d.to_string()),
        V::Time(t) => Value::String(t.to_string()),
        V::Ts(t) => Value::String(t.to_string()),
        V::TsTz(t) => Value::String(t.to_rfc3339()),
        V::Json(j) => Value::String(j.to_string()),
        V::Uuid(u) => Value::String(u.to_string()),
    }
}

// ---- reading rows ------------------------------------------------------------------------------

/// How a column is read: `Numeric` columns may come as text (beyond what `Decimal` holds) and
/// are turned back into numbers.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Hint {
    Plain,
    Numeric,
    /// JSON stored as text (MariaDB): compared as a document.
    Json,
}

macro_rules! v_cascade {
    ($row:expr, $i:expr; $($t:ty => $conv:expr),+ $(,)?) => {{
        let row = $row;
        let i = $i;
        $(
            if let Ok(v) = row.try_get::<Option<$t>, _>(i) {
                return v.map($conv).unwrap_or(V::Null);
            }
        )+
        if let Ok(v) = row.try_get_unchecked::<Option<String>, _>(i)
            && v.as_deref().is_none_or(|s| !s.chars().any(|c| c.is_control() && !c.is_whitespace()))
        {
            return v.map(V::Text).unwrap_or(V::Null);
        }
        if let Ok(v) = row.try_get_unchecked::<Option<Vec<u8>>, _>(i) {
            return v.map(V::Bytes).unwrap_or(V::Null);
        }
        V::Null
    }};
}

fn sqlite_v(row: &SqliteRow, i: usize) -> V {
    v_cascade!(row, i;
        i64 => |v| V::Int(v as i128),
        f64 => V::F64,
        String => V::Text,
        Vec<u8> => V::Bytes,
    )
}

fn mysql_v(row: &MySqlRow, i: usize) -> V {
    let ty = row.column(i).type_info().name();
    if ty == "FLOAT"
        && let Ok(v) = row.try_get::<Option<f32>, _>(i)
    {
        return v.map(V::F32).unwrap_or(V::Null);
    }
    // As the server writes it: sqlx's Decimal rounds what has more than 28 digits.
    if ty == "DECIMAL"
        && let Ok(v) = row.try_get_unchecked::<Option<String>, _>(i)
    {
        return v.map(V::Text).unwrap_or(V::Null);
    }
    v_cascade!(row, i;
        i64 => |v| V::Int(v as i128),
        u64 => |v| V::Int(v as i128),
        f64 => V::F64,
        Decimal => V::Dec,
        String => V::Text,
        NaiveDateTime => V::Ts,
        DateTime<Utc> => V::TsTz,
        NaiveDate => V::Date,
        NaiveTime => V::Time,
        serde_json::Value => V::Json,
        Vec<u8> => V::Bytes,
    )
}

fn pg_v(row: &PgRow, i: usize) -> V {
    v_cascade!(row, i;
        bool => V::Bool,
        i16 => |v| V::Int(v as i128),
        i32 => |v| V::Int(v as i128),
        i64 => |v| V::Int(v as i128),
        f32 => V::F32,
        f64 => V::F64,
        Decimal => V::Dec,
        String => V::Text,
        uuid::Uuid => V::Uuid,
        NaiveDateTime => V::Ts,
        DateTime<Utc> => V::TsTz,
        NaiveDate => V::Date,
        NaiveTime => V::Time,
        serde_json::Value => V::Json,
        Vec<u8> => V::Bytes,
    )
}

fn cli_v(v: sqlite_cli::CliValue) -> V {
    use sqlite_cli::CliValue;
    match v {
        CliValue::Null => V::Null,
        CliValue::Int(n) => V::Int(n as i128),
        CliValue::Real(r) => V::F64(r),
        CliValue::Text(s) => V::Text(s),
        CliValue::Blob(b) => V::Bytes(b),
    }
}

fn fix(v: V, hint: Hint) -> V {
    match (hint, v) {
        (Hint::Numeric, V::Text(s)) => match Decimal::from_str_exact(s.trim()) {
            Ok(d) => V::Dec(d),
            Err(_) => numeric_text(&s).unwrap_or(V::Text(s)),
        },
        (Hint::Json, V::Text(s)) => match serde_json::from_str::<Value>(&s) {
            Ok(j) => V::Json(j),
            Err(_) => V::Text(s),
        },
        (_, v) => v,
    }
}

type Batch = Result<Vec<Vec<V>>>;

/// Reads the rows of `sql` on a connection of its own, in batches, until the receiver is gone.
fn spawn_reader(session: Arc<Session>, sql: String, hints: Vec<Hint>, paged: bool) -> mpsc::Receiver<Batch> {
    let (tx, rx) = mpsc::channel::<Batch>(4);
    tokio::spawn(async move {
        if let Err(e) = read_rows(&session, &sql, &hints, paged, &tx).await {
            let _ = tx.send(Err(e)).await;
        }
    });
    rx
}

async fn read_rows(session: &Session, sql: &str, hints: &[Hint], paged: bool, tx: &mpsc::Sender<Batch>) -> Result<()> {
    let convert = |values: Vec<V>| -> Vec<V> { values.into_iter().zip(hints).map(|(v, h)| fix(v, *h)).collect() };
    macro_rules! stream {
        ($pool:expr, $cell:expr, $setup:expr) => {{
            // A connection of its own, closed when the comparison ends or is cancelled.
            let mut conn = $pool.acquire().await?.detach();
            if let Some(setup) = $setup {
                conn.execute(sqlx::raw_sql(setup)).await?;
            }
            let mut rows = sqlx::query(AssertSqlSafe(sql.to_owned())).fetch(&mut conn);
            let mut batch = Vec::with_capacity(BATCH);
            loop {
                let next = tokio::select! {
                    _ = tx.closed() => return Ok(()),
                    r = rows.try_next() => r?,
                };
                let Some(row) = next else { break };
                batch.push(convert((0..row.len()).map(|i| $cell(&row, i)).collect()));
                if batch.len() == BATCH && tx.send(Ok(std::mem::take(&mut batch))).await.is_err() {
                    return Ok(());
                }
            }
            if !batch.is_empty() {
                let _ = tx.send(Ok(batch)).await;
            }
        }};
    }
    match &session.backend {
        Backend::Sqlite { pool, .. } => stream!(pool, sqlite_v, None::<&'static str>),
        // A side waiting for the other one must not be cut off by the server's write timeout.
        Backend::MySql { pool, .. } => stream!(pool, mysql_v, Some("SET SESSION net_write_timeout = 86400")),
        Backend::Postgres { pool, .. } => stream!(pool, pg_v, None::<&'static str>),
        Backend::SqliteSsh(remote) if paged => {
            // Both sides on the same sqlite3 process: one page at a time, the process released
            // between pages so the other side can read its own.
            let mut offset = 0usize;
            loop {
                let mut page = Vec::new();
                {
                    let mut rows = remote.stream(&format!("{sql} LIMIT {REMOTE_PAGE} OFFSET {offset}")).await?;
                    while let Some(values) = rows.next().await? {
                        page.push(convert(values.into_iter().map(cli_v).collect()));
                    }
                }
                let n = page.len();
                offset += n;
                for chunk in page.chunks(BATCH) {
                    if tx.send(Ok(chunk.to_vec())).await.is_err() {
                        return Ok(());
                    }
                }
                if n < REMOTE_PAGE {
                    break;
                }
            }
        }
        Backend::SqliteSsh(remote) => {
            let mut rows = remote.stream(sql).await?;
            let mut batch = Vec::with_capacity(BATCH);
            loop {
                let next = tokio::select! {
                    _ = tx.closed() => return Ok(()),
                    r = rows.next() => r?,
                };
                let Some(values) = next else { break };
                batch.push(convert(values.into_iter().map(cli_v).collect()));
                if batch.len() == BATCH && tx.send(Ok(std::mem::take(&mut batch))).await.is_err() {
                    return Ok(());
                }
            }
            if !batch.is_empty() {
                let _ = tx.send(Ok(batch)).await;
            }
        }
    }
    Ok(())
}

/// One side of the merge: its rows in order, checked to be strictly increasing on the key.
struct Reader {
    rx: mpsc::Receiver<Batch>,
    buf: std::vec::IntoIter<Vec<V>>,
    cancel: watch::Receiver<bool>,
    read: Arc<AtomicU64>,
    prev: Option<Vec<V>>,
    nk: usize,
    /// Key columns read as another kind to match the other side's ([`key_norm`]).
    norms: Vec<Option<KeyKind>>,
    /// Said with an order error when some key columns are normalized.
    note: Option<String>,
    side: &'static str,
    table: String,
}

/// Why keys normalized to match the other side may not come in order or be unique.
fn key_note(columns: &[&str]) -> Option<String> {
    (!columns.is_empty()).then(|| {
        format!(
            " Its key column {} is compared by value with the other table's, of another type: \
             its values here must all be written the same way (dates as YYYY-MM-DD HH:MM:SS).",
            columns.join(", ")
        )
    })
}

impl Reader {
    /// The next row: its key as it is matched with the other side's, and its values.
    async fn next(&mut self) -> Result<Option<(Vec<V>, Vec<V>)>> {
        loop {
            if let Some(row) = self.buf.next() {
                let key: Vec<V> = row[..self.nk]
                    .iter()
                    .enumerate()
                    .map(|(i, v)| match self.norms.get(i).copied().flatten() {
                        Some(k) => norm_key(v, k),
                        None => v.clone(),
                    })
                    .collect();
                if let Some(prev) = &self.prev {
                    let note = self.note.as_deref().unwrap_or("");
                    match cmp_keys(prev, &key) {
                        std::cmp::Ordering::Less => {}
                        std::cmp::Ordering::Equal => {
                            return Err(Error::msg(format!(
                                "The key isn't unique in the {} table {}: two rows have the same key. Pick other key columns.{note}",
                                self.side, self.table
                            )));
                        }
                        std::cmp::Ordering::Greater => {
                            return Err(Error::msg(format!(
                                "The rows of the {} table {} didn't come in key order, so they can't be compared.{note}",
                                self.side, self.table
                            )));
                        }
                    }
                }
                self.prev = Some(key.clone());
                self.read.fetch_add(1, AtomicOrdering::Relaxed);
                return Ok(Some((key, row)));
            }
            let got = tokio::select! {
                biased;
                _ = self.cancel.wait_for(|c| *c) => return Err(Error::msg(CANCELLED)),
                m = self.rx.recv() => m,
            };
            match got {
                None => return Ok(None),
                Some(Err(e)) => return Err(e),
                Some(Ok(batch)) => self.buf = batch.into_iter(),
            }
        }
    }
}

const CANCELLED: &str = "Comparison cancelled";

/// What differs, row by row.
pub enum Diff {
    /// Source row, target row, indexes of the differing columns.
    Changed(Vec<V>, Vec<V>, Vec<usize>),
    OnlySource(Vec<V>),
    OnlyTarget(Vec<V>),
}

#[derive(Serialize, Default, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    pub identical: u64,
    pub different: u64,
    pub only_source: u64,
    pub only_target: u64,
}

/// The merge join: rows `[key.., compared.., copied..]`; only `compared` decides "different".
async fn merge(
    src: &mut Reader,
    tgt: &mut Reader,
    compared: std::ops::Range<usize>,
    mut on: impl FnMut(Diff) -> Result<()>,
) -> Result<Counts> {
    let mut counts = Counts::default();
    let mut a = src.next().await?;
    let mut b = tgt.next().await?;
    loop {
        match (a.take(), b.take()) {
            (None, None) => break,
            (Some((_, x)), None) => {
                counts.only_source += 1;
                on(Diff::OnlySource(x))?;
                a = src.next().await?;
            }
            (None, Some((_, y))) => {
                counts.only_target += 1;
                on(Diff::OnlyTarget(y))?;
                b = tgt.next().await?;
            }
            (Some((kx, x)), Some((ky, y))) => match cmp_keys(&kx, &ky) {
                std::cmp::Ordering::Less => {
                    counts.only_source += 1;
                    on(Diff::OnlySource(x))?;
                    b = Some((ky, y));
                    a = src.next().await?;
                }
                std::cmp::Ordering::Greater => {
                    counts.only_target += 1;
                    on(Diff::OnlyTarget(y))?;
                    a = Some((kx, x));
                    b = tgt.next().await?;
                }
                std::cmp::Ordering::Equal => {
                    let changed: Vec<usize> = compared.clone().filter(|&i| !same(&x[i], &y[i])).collect();
                    if changed.is_empty() {
                        counts.identical += 1;
                    } else {
                        counts.different += 1;
                        on(Diff::Changed(x, y, changed))?;
                    }
                    a = src.next().await?;
                    b = tgt.next().await?;
                }
            },
        }
    }
    Ok(counts)
}

// ---- the plan: columns, queries, statements ------------------------------------------------------

#[derive(Deserialize, Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TableRef {
    pub namespace: String,
    pub table: String,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CompareRequest {
    /// Chosen by the caller, to follow the progress, cancel, and build the script later.
    pub job: u64,
    pub source: TableRef,
    pub target: TableRef,
    /// Key columns (source names).
    pub key: Vec<String>,
    /// Columns left out of the comparison (source names); still copied by INSERTs.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Differing rows kept per category.
    #[serde(default)]
    pub cap: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Dialect {
    Sqlite,
    MySql,
    Postgres,
}

struct Col {
    name: String,
    /// Lower case: `integer`, `character varying(20)`, `varchar`...
    ty: String,
    generated: bool,
    identity_always: bool,
    /// Postgres: filled by a sequence (serial or identity), which explicit values leave behind.
    sequence: bool,
}

/// What to read on each side and how to write to the target.
struct Plan {
    dialect: Dialect,
    target_dialect: Dialect,
    /// Quoted, schema-qualified target table.
    target: String,
    target_label: String,
    /// Source and target column names, in row order: key, compared, copied.
    source_names: Vec<String>,
    target_names: Vec<String>,
    source_types: Vec<String>,
    target_types: Vec<String>,
    nk: usize,
    ncmp: usize,
    /// How each side's key columns are read to match the other's ([`key_norm`]).
    source_norms: Vec<Option<KeyKind>>,
    target_norms: Vec<Option<KeyKind>>,
    /// Can be given in an INSERT / set by an UPDATE on the target.
    insertable: Vec<bool>,
    updatable: Vec<bool>,
    overriding: bool,
    /// Target columns backed by a sequence, given explicit values by the script.
    sequences: Vec<String>,
    only_source_columns: Vec<String>,
    only_target_columns: Vec<String>,
    excluded: Vec<String>,
}

fn dialect_of(s: &Session) -> Dialect {
    match s.backend {
        Backend::Sqlite { .. } | Backend::SqliteSsh(_) => Dialect::Sqlite,
        Backend::MySql { .. } => Dialect::MySql,
        Backend::Postgres { .. } => Dialect::Postgres,
    }
}

fn quote_in(d: Dialect, ident: &str) -> String {
    if d == Dialect::MySql { quote_mysql(ident) } else { quote_ansi(ident) }
}

async fn table_columns(s: &Session, t: &TableRef) -> Result<Vec<Col>> {
    let sql: &'static str = match dialect_of(s) {
        Dialect::Postgres => {
            "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), \
               CASE WHEN a.attgenerated <> '' THEN 'YES' ELSE 'NO' END, \
               CASE WHEN a.attidentity = 'a' THEN 'YES' ELSE 'NO' END, \
               CASE WHEN pg_get_serial_sequence(format('%I.%I', n.nspname, c.relname), a.attname) IS NULL \
                 THEN 'NO' ELSE 'YES' END \
             FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum"
        }
        // MariaDB's JSON is a LONGTEXT checked by json_valid(): compared as JSON too.
        Dialect::MySql if s.version.contains("MariaDB") => {
            "SELECT c.COLUMN_NAME, CASE WHEN c.DATA_TYPE = 'longtext' AND EXISTS (SELECT 1 FROM information_schema.CHECK_CONSTRAINTS k \
                 WHERE k.CONSTRAINT_SCHEMA = c.TABLE_SCHEMA AND k.TABLE_NAME = c.TABLE_NAME \
                   AND k.CHECK_CLAUSE = CONCAT('json_valid(`', c.COLUMN_NAME, '`)')) THEN 'json' ELSE c.DATA_TYPE END, \
               CASE WHEN c.EXTRA LIKE '%STORED GENERATED%' OR c.EXTRA LIKE '%VIRTUAL GENERATED%' \
                 OR c.EXTRA LIKE '%PERSISTENT GENERATED%' THEN 'YES' ELSE 'NO' END, 'NO', 'NO' \
             FROM information_schema.COLUMNS c WHERE c.TABLE_SCHEMA = ? AND c.TABLE_NAME = ? ORDER BY c.ORDINAL_POSITION"
        }
        Dialect::MySql => {
            "SELECT COLUMN_NAME, DATA_TYPE, CASE WHEN EXTRA LIKE '%STORED GENERATED%' OR EXTRA LIKE '%VIRTUAL GENERATED%' \
               OR EXTRA LIKE '%PERSISTENT GENERATED%' THEN 'YES' ELSE 'NO' END, 'NO', 'NO' \
             FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION"
        }
        Dialect::Sqlite => {
            "SELECT name, type, CASE WHEN hidden IN (2, 3) THEN 'YES' ELSE 'NO' END, 'NO', 'NO' \
             FROM pragma_table_xinfo(?2, ?1) WHERE hidden <> 1 ORDER BY cid"
        }
    };
    let rows = s.meta_strings(sql, &[&t.namespace, &t.table]).await?;
    if rows.is_empty() {
        return Err(Error::msg(format!("Table {}.{} not found", t.namespace, t.table)));
    }
    Ok(rows
        .into_iter()
        .map(|r| {
            let get = |i: usize| r.get(i).cloned().flatten().unwrap_or_default();
            Col {
                name: get(0),
                ty: get(1).to_lowercase(),
                generated: get(2) == "YES",
                identity_always: get(3) == "YES",
                sequence: get(4) == "YES",
            }
        })
        .collect())
}

/// Arrays (`character varying(20)[]`, `time without time zone[]`) are none of the scalar types
/// below: they are read, compared and written as text (`{a,b}`).
fn pg_array(ty: &str) -> bool {
    ty.ends_with("[]")
}

fn pg_text_like(ty: &str) -> bool {
    !pg_array(ty)
        && (ty == "text"
            || ty == "name"
            || ty == "\"char\""
            || ty.starts_with("character")
            || ty.starts_with("varchar"))
}

/// Postgres types read as they are; the others are read as text (their input syntax).
fn pg_native(ty: &str) -> bool {
    if pg_array(ty) {
        return false;
    }
    pg_text_like(ty)
        || matches!(
            ty,
            "boolean"
                | "smallint"
                | "integer"
                | "bigint"
                | "real"
                | "double precision"
                | "uuid"
                | "date"
                | "json"
                | "jsonb"
                | "bytea"
        )
        || ty.starts_with("timestamp")
        || ty.starts_with("time without time zone")
        || (ty.starts_with("time(") && ty.ends_with("without time zone"))
}

fn my_text_like(ty: &str) -> bool {
    matches!(ty, "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set")
}

impl Plan {
    /// The SELECT of one side, ordered by the key in byte order.
    fn select(d: Dialect, t: &TableRef, names: &[String], types: &[String], nk: usize) -> (String, Vec<Hint>) {
        let q = |c: &str| quote_in(d, c);
        let mut exprs = Vec::new();
        let mut hints = Vec::new();
        let mut order = Vec::new();
        let table = if t.namespace.is_empty() { q(&t.table) } else { format!("{}.{}", q(&t.namespace), q(&t.table)) };
        for (i, (name, ty)) in names.iter().zip(types).enumerate() {
            let col = q(name);
            let (expr, hint, ord) = match d {
                // Ordered by the table's column, as a number: a bare name in ORDER BY would be
                // the output column, `{col}::text`, so the rows would come in text order.
                Dialect::Postgres if ty.starts_with("numeric") && !pg_array(ty) => {
                    (format!("{col}::text"), Hint::Numeric, format!("{table}.{col} NULLS FIRST"))
                }
                Dialect::Postgres if pg_text_like(ty) => {
                    (col.clone(), Hint::Plain, format!("{col} COLLATE \"C\" NULLS FIRST"))
                }
                Dialect::Postgres if pg_native(ty) => (col.clone(), Hint::Plain, format!("{col} NULLS FIRST")),
                Dialect::Postgres => {
                    (format!("{col}::text"), Hint::Plain, format!("{col}::text COLLATE \"C\" NULLS FIRST"))
                }
                Dialect::MySql if ty == "decimal" => (col.clone(), Hint::Numeric, col.clone()),
                Dialect::MySql if ty == "json" => (col.clone(), Hint::Json, col.clone()),
                // Bytes of UTF-8, whatever the column's character set.
                Dialect::MySql if my_text_like(ty) => {
                    (col.clone(), Hint::Plain, format!("CAST(CONVERT({col} USING utf8mb4) AS BINARY)"))
                }
                Dialect::MySql => (col.clone(), Hint::Plain, col.clone()),
                Dialect::Sqlite => (col.clone(), Hint::Plain, format!("{col} COLLATE BINARY")),
            };
            exprs.push(expr);
            hints.push(hint);
            if i < nk {
                order.push(ord);
            }
        }
        (format!("SELECT {} FROM {table} ORDER BY {}", exprs.join(", "), order.join(", ")), hints)
    }

    async fn new(src: &Session, tgt: &Session, req: &CompareRequest) -> Result<Plan> {
        if req.key.is_empty() {
            return Err(Error::msg("Pick the key columns that match the rows of both tables"));
        }
        let (scols, tcols) = (table_columns(src, &req.source).await?, table_columns(tgt, &req.target).await?);
        // Columns match by name: exactly, else regardless of case.
        let find = |name: &str| {
            tcols.iter().position(|c| c.name == name).or_else(|| {
                let same: Vec<usize> = (0..tcols.len()).filter(|&i| tcols[i].name.eq_ignore_ascii_case(name)).collect();
                if same.len() == 1 { Some(same[0]) } else { None }
            })
        };
        let pairs: Vec<(usize, usize)> =
            scols.iter().enumerate().filter_map(|(i, c)| find(&c.name).map(|j| (i, j))).collect();
        let matched_t: std::collections::HashSet<usize> = pairs.iter().map(|p| p.1).collect();
        let only_source_columns =
            scols.iter().filter(|c| find(&c.name).is_none()).map(|c| c.name.clone()).collect::<Vec<_>>();
        let only_target_columns = tcols
            .iter()
            .enumerate()
            .filter(|(j, _)| !matched_t.contains(j))
            .map(|(_, c)| c.name.clone())
            .collect::<Vec<_>>();

        let pair_of = |name: &str| pairs.iter().find(|(i, _)| scols[*i].name == name).copied();
        let mut order: Vec<(usize, usize)> = Vec::new();
        for k in &req.key {
            let p = pair_of(k).ok_or_else(|| Error::msg(format!("The key column {k} isn't in both tables")))?;
            order.push(p);
        }
        let excluded: Vec<String> =
            req.exclude.iter().filter(|e| !req.key.contains(e) && pair_of(e).is_some()).cloned().collect();
        let rest = |want_excluded: bool| {
            pairs
                .iter()
                .filter(|(i, _)| !req.key.contains(&scols[*i].name))
                .filter(|(i, _)| excluded.contains(&scols[*i].name) == want_excluded)
                .copied()
                .collect::<Vec<_>>()
        };
        let compared = rest(false);
        let copied = rest(true);
        let ncmp = compared.len();
        order.extend(compared);
        order.extend(copied);

        let (sd, td) = (dialect_of(src), dialect_of(tgt));
        let target = if req.target.namespace.is_empty() {
            quote_in(td, &req.target.table)
        } else {
            format!("{}.{}", quote_in(td, &req.target.namespace), quote_in(td, &req.target.table))
        };
        let tc = |p: &(usize, usize)| &tcols[p.1];
        let kinds: Vec<(KeyKind, KeyKind)> =
            order[..req.key.len()].iter().map(|p| (key_kind(sd, &scols[p.0].ty), key_kind(td, &tc(p).ty))).collect();
        Ok(Plan {
            source_norms: kinds.iter().map(|&(s, t)| key_norm(s, t)).collect(),
            target_norms: kinds.iter().map(|&(s, t)| key_norm(t, s)).collect(),
            dialect: sd,
            target_dialect: td,
            target,
            target_label: req.target.table.clone(),
            source_names: order.iter().map(|p| scols[p.0].name.clone()).collect(),
            target_names: order.iter().map(|p| tc(p).name.clone()).collect(),
            source_types: order.iter().map(|p| scols[p.0].ty.clone()).collect(),
            target_types: order.iter().map(|p| tc(p).ty.clone()).collect(),
            nk: req.key.len(),
            ncmp,
            insertable: order.iter().map(|p| !tc(p).generated).collect(),
            updatable: order.iter().map(|p| !tc(p).generated && !tc(p).identity_always).collect(),
            overriding: td == Dialect::Postgres && order.iter().any(|p| tc(p).identity_always),
            sequences: order
                .iter()
                .filter(|p| td == Dialect::Postgres && tc(p).sequence && !tc(p).generated)
                .map(|p| tc(p).name.clone())
                .collect(),
            only_source_columns,
            only_target_columns,
            excluded,
        })
    }

    fn queries(&self, req: &CompareRequest) -> ((String, Vec<Hint>), (String, Vec<Hint>)) {
        (
            Plan::select(self.dialect, &req.source, &self.source_names, &self.source_types, self.nk),
            Plan::select(self.target_dialect, &req.target, &self.target_names, &self.target_types, self.nk),
        )
    }

    fn key_note(&self, norms: &[Option<KeyKind>], names: &[String]) -> Option<String> {
        let cols: Vec<&str> = norms.iter().zip(names).filter(|(n, _)| n.is_some()).map(|(_, c)| c.as_str()).collect();
        key_note(&cols)
    }

    fn compared(&self) -> std::ops::Range<usize> {
        self.nk..self.nk + self.ncmp
    }

    // ---- statements for the target ----

    fn lit(&self, v: &V, i: usize) -> String {
        literal(v, self.target_dialect, &self.target_types[i])
    }

    fn where_key(&self, row: &[V]) -> String {
        (0..self.nk)
            .map(|i| {
                let col = quote_in(self.target_dialect, &self.target_names[i]);
                match &row[i] {
                    V::Null => format!("{col} IS NULL"),
                    v => format!("{col} = {}", self.lit(v, i)),
                }
            })
            .collect::<Vec<_>>()
            .join(" AND ")
    }

    fn delete(&self, target_row: &[V]) -> String {
        format!("DELETE FROM {} WHERE {};", self.target, self.where_key(target_row))
    }

    /// `None` when none of the differing columns can be set (generated columns). The row is found
    /// by the target's own key values (they may be written another way than the source's).
    fn update(&self, source_row: &[V], target_row: &[V], changed: &[usize]) -> Option<String> {
        let sets: Vec<String> = changed
            .iter()
            .filter(|&&i| self.updatable[i])
            .map(|&i| {
                format!("{} = {}", quote_in(self.target_dialect, &self.target_names[i]), self.lit(&source_row[i], i))
            })
            .collect();
        if sets.is_empty() {
            return None;
        }
        Some(format!("UPDATE {} SET {} WHERE {};", self.target, sets.join(", "), self.where_key(target_row)))
    }

    /// Moves the sequences of the target's serial / identity columns past the values the script
    /// wrote, so the next rows the application inserts don't collide with them. Never backwards
    /// (`nextval` when the sequence is already ahead), and an empty table is fine (`max` is NULL,
    /// which `GREATEST` skips).
    fn setvals(&self) -> Vec<String> {
        self.sequences
            .iter()
            .map(|c| {
                let seq = format!(
                    "pg_get_serial_sequence({}, {})",
                    quoted(Dialect::Postgres, &self.target),
                    quoted(Dialect::Postgres, c)
                );
                format!(
                    "SELECT setval({seq}, GREATEST((SELECT max({}) FROM {})::bigint + 1, nextval({seq})), false);",
                    quote_ansi(c),
                    self.target
                )
            })
            .collect()
    }

    fn insert(&self, source_row: &[V]) -> String {
        let idx: Vec<usize> = (0..source_row.len()).filter(|&i| self.insertable[i]).collect();
        let cols: Vec<String> = idx.iter().map(|&i| quote_in(self.target_dialect, &self.target_names[i])).collect();
        let vals: Vec<String> = idx.iter().map(|&i| self.lit(&source_row[i], i)).collect();
        let overriding = if self.overriding { " OVERRIDING SYSTEM VALUE" } else { "" };
        format!("INSERT INTO {} ({}){overriding} VALUES ({});", self.target, cols.join(", "), vals.join(", "))
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

fn quoted(d: Dialect, s: &str) -> String {
    match d {
        // Also safe through the remote sqlite3 shell (NUL and CR written as char()).
        Dialect::Sqlite => sqlite_cli::literal(Some(s)),
        // MySQL treats backslash as an escape character in string literals.
        Dialect::MySql => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''")),
        Dialect::Postgres => format!("'{}'", s.replace('\'', "''")),
    }
}

fn float_literal(v: f64, d: Dialect, shortest: String) -> String {
    if v.is_nan() {
        return if d == Dialect::Postgres { "'NaN'".into() } else { "NULL".into() };
    }
    if v.is_infinite() {
        let neg = if v < 0.0 { "-" } else { "" };
        return match d {
            Dialect::Postgres => format!("'{neg}Infinity'"),
            Dialect::Sqlite => format!("{neg}9e999"),
            Dialect::MySql => "NULL".into(),
        };
    }
    // Very large or small values in exponent form (see `float_out` of the dumps).
    let a = v.abs();
    if a != 0.0 && !(1e-5..1e16).contains(&a) { format!("{v:e}") } else { shortest }
}

/// The value as an SQL literal for a column of type `ty` (lower case) of the target.
/// Same rules as the dumps: exact numbers, quoted text (backslashes doubled for MySQL), blobs
/// in hex, booleans as the dialect writes them.
fn literal(v: &V, d: Dialect, ty: &str) -> String {
    // Not an array of them (`bytea[]`): its text is written as it is.
    let binary_column = !ty.ends_with("[]") && (ty.contains("bytea") || ty.contains("blob") || ty.contains("binary"));
    match v {
        V::Null => "NULL".into(),
        V::Int(n) if d == Dialect::Postgres && ty == "boolean" => if *n != 0 { "TRUE" } else { "FALSE" }.into(),
        V::Int(n) => n.to_string(),
        V::Dec(x) => x.to_string(),
        V::Big(x) => x.trim().to_owned(),
        V::F64(f) => float_literal(*f, d, f.to_string()),
        V::F32(f) => float_literal(*f as f64, d, f.to_string()),
        V::Bool(b) => match (d, b) {
            (Dialect::Sqlite, true) => "1".into(),
            (Dialect::Sqlite, false) => "0".into(),
            (_, true) => "TRUE".into(),
            (_, false) => "FALSE".into(),
        },
        V::Text(s) if binary_column => literal(&V::Bytes(s.as_bytes().to_vec()), d, ty),
        V::Text(s) => quoted(d, s),
        V::Bytes(b) => match d {
            Dialect::Postgres => format!("'\\x{}'::bytea", hex(b)),
            _ => format!("X'{}'", hex(b)),
        },
        V::Date(x) => quoted(d, &x.to_string()),
        V::Time(x) => quoted(d, &x.to_string()),
        V::Ts(x) => quoted(d, &x.to_string()),
        // MySQL sessions run in UTC (sqlx sets time_zone '+00:00'), and TIMESTAMP takes no zone.
        V::TsTz(x) if d == Dialect::MySql => quoted(d, &x.naive_utc().to_string()),
        V::TsTz(x) => quoted(d, &x.to_rfc3339()),
        V::Json(j) => quoted(d, &j.to_string()),
        V::Uuid(u) => quoted(d, &u.to_string()),
    }
}

/// Text for a `-- ...` line: a line break would end the comment.
fn comment(s: &str) -> String {
    s.chars().map(|c| if c.is_control() || c == '\u{2028}' || c == '\u{2029}' { ' ' } else { c }).collect()
}

// ---- jobs ----------------------------------------------------------------------------------------

/// A comparison, running or done.
struct Job {
    cancel: watch::Sender<bool>,
    source_read: Arc<AtomicU64>,
    target_read: Arc<AtomicU64>,
    done: std::sync::Mutex<Option<Arc<Done>>>,
}

/// A finished comparison and the rows it kept.
struct Done {
    request: CompareRequest,
    source_conn: String,
    target_conn: String,
    plan: Plan,
    counts: Counts,
    kept: Kept,
}

#[derive(Default)]
struct Kept {
    different: Vec<(Vec<V>, Vec<V>, Vec<usize>)>,
    only_source: Vec<Vec<V>>,
    only_target: Vec<Vec<V>>,
}

fn jobs() -> &'static std::sync::Mutex<HashMap<u64, Arc<Job>>> {
    static JOBS: OnceLock<std::sync::Mutex<HashMap<u64, Arc<Job>>>> = OnceLock::new();
    JOBS.get_or_init(Default::default)
}

fn job(id: u64) -> Option<Arc<Job>> {
    jobs().lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned()
}

fn done(id: u64) -> Result<Arc<Done>> {
    job(id)
        .and_then(|j| j.done.lock().unwrap_or_else(|e| e.into_inner()).clone())
        .ok_or_else(|| Error::msg("This comparison is no longer available: compare again"))
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub source_rows: u64,
    pub target_rows: u64,
}

pub fn progress(id: u64) -> Option<Progress> {
    job(id).map(|j| Progress {
        source_rows: j.source_read.load(AtomicOrdering::Relaxed),
        target_rows: j.target_read.load(AtomicOrdering::Relaxed),
    })
}

pub fn cancel(id: u64) {
    if let Some(j) = job(id) {
        let _ = j.cancel.send(true);
    }
}

/// Forgets comparisons (their tab was closed or compared again).
pub fn release(ids: &[u64]) {
    let mut all = jobs().lock().unwrap_or_else(|e| e.into_inner());
    for id in ids {
        if let Some(j) = all.remove(id) {
            let _ = j.cancel.send(true);
        }
    }
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DiffRow {
    pub source: Vec<Value>,
    pub target: Vec<Value>,
    /// Indexes (in `key` + `columns`) of the differing columns.
    pub changed: Vec<usize>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CompareResult {
    pub key: Vec<String>,
    /// Compared columns (source names), after the key.
    pub columns: Vec<String>,
    pub excluded: Vec<String>,
    pub only_source_columns: Vec<String>,
    pub only_target_columns: Vec<String>,
    pub source_rows: u64,
    pub target_rows: u64,
    pub counts: Counts,
    /// Kept rows, `key` + `columns` values.
    pub different: Vec<DiffRow>,
    pub only_source: Vec<Vec<Value>>,
    pub only_target: Vec<Vec<Value>>,
    /// Every differing row was kept: the sync script can be built and applied from here.
    pub complete: bool,
    pub elapsed_ms: f64,
}

/// Compares the rows of two tables. `request.job` follows it ([`progress`], [`cancel`]) and
/// keeps its rows for the sync script.
pub async fn compare(
    source_conn: &str,
    src: Arc<Session>,
    target_conn: &str,
    tgt: Arc<Session>,
    request: CompareRequest,
) -> Result<CompareResult> {
    let start = Instant::now();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let job = Arc::new(Job {
        cancel: cancel_tx,
        source_read: Default::default(),
        target_read: Default::default(),
        done: Default::default(),
    });
    if let Some(old) = jobs().lock().unwrap_or_else(|e| e.into_inner()).insert(request.job, job.clone()) {
        let _ = old.cancel.send(true);
    }
    let plan = Plan::new(&src, &tgt, &request).await?;
    let cap = request.cap.unwrap_or(DEFAULT_CAP);
    let mut kept = Kept::default();
    let counts = run(&plan, &request, src, tgt, &job, cancel_rx, |d| {
        match d {
            Diff::Changed(s, t, c) if kept.different.len() < cap => kept.different.push((s, t, c)),
            Diff::OnlySource(s) if kept.only_source.len() < cap => kept.only_source.push(s),
            Diff::OnlyTarget(t) if kept.only_target.len() < cap => kept.only_target.push(t),
            _ => {}
        }
        Ok(())
    })
    .await?;

    let shown = plan.nk + plan.ncmp;
    let show = |row: &[V]| row[..shown].iter().map(display).collect::<Vec<_>>();
    let complete = kept.different.len() as u64 == counts.different
        && kept.only_source.len() as u64 == counts.only_source
        && kept.only_target.len() as u64 == counts.only_target;
    let result = CompareResult {
        key: plan.source_names[..plan.nk].to_vec(),
        columns: plan.source_names[plan.nk..shown].to_vec(),
        excluded: plan.excluded.clone(),
        only_source_columns: plan.only_source_columns.clone(),
        only_target_columns: plan.only_target_columns.clone(),
        source_rows: job.source_read.load(AtomicOrdering::Relaxed),
        target_rows: job.target_read.load(AtomicOrdering::Relaxed),
        counts,
        different: kept
            .different
            .iter()
            .map(|(s, t, c)| DiffRow { source: show(s), target: show(t), changed: c.clone() })
            .collect(),
        only_source: kept.only_source.iter().map(|r| show(r)).collect(),
        only_target: kept.only_target.iter().map(|r| show(r)).collect(),
        complete,
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
    };
    *job.done.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(Done {
        request,
        source_conn: source_conn.to_owned(),
        target_conn: target_conn.to_owned(),
        plan,
        counts,
        kept,
    }));
    Ok(result)
}

/// Reads both sides and merges them.
async fn run(
    plan: &Plan,
    request: &CompareRequest,
    src: Arc<Session>,
    tgt: Arc<Session>,
    job: &Job,
    cancel: watch::Receiver<bool>,
    on: impl FnMut(Diff) -> Result<()>,
) -> Result<Counts> {
    // Both sides through one remote sqlite3 process: read page by page (see `read_rows`).
    let paged = Arc::ptr_eq(&src, &tgt) && matches!(src.backend, Backend::SqliteSsh(_));
    let ((ssql, shints), (tsql, thints)) = plan.queries(request);
    let mut a = Reader {
        rx: spawn_reader(src, ssql, shints, paged),
        buf: Vec::new().into_iter(),
        cancel: cancel.clone(),
        read: job.source_read.clone(),
        prev: None,
        nk: plan.nk,
        norms: plan.source_norms.clone(),
        note: plan.key_note(&plan.source_norms, &plan.source_names),
        side: "source",
        table: request.source.table.clone(),
    };
    let mut b = Reader {
        rx: spawn_reader(tgt, tsql, thints, paged),
        buf: Vec::new().into_iter(),
        cancel,
        read: job.target_read.clone(),
        prev: None,
        nk: plan.nk,
        norms: plan.target_norms.clone(),
        note: plan.key_note(&plan.target_norms, &plan.target_names),
        side: "target",
        table: request.target.table.clone(),
    };
    merge(&mut a, &mut b, plan.compared(), on).await
}

// ---- sync script -----------------------------------------------------------------------------------

#[derive(Deserialize, Clone, Copy, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ScriptOptions {
    pub insert: bool,
    pub update: bool,
    pub delete: bool,
}

/// The statements of each category, for the jobs in order (parents before children):
/// deletes run children first, then updates, then inserts parents first.
struct Statements {
    deletes: Vec<Vec<String>>,
    updates: Vec<Vec<String>>,
    inserts: Vec<Vec<String>>,
    /// `setval` of the sequences of the tables written to (Postgres), after everything else.
    sequences: Vec<Vec<String>>,
}

fn statements(done: &[Arc<Done>], o: ScriptOptions) -> Statements {
    let mut s = Statements { deletes: vec![], updates: vec![], inserts: vec![], sequences: vec![] };
    for d in done {
        let p = &d.plan;
        s.deletes.push(if o.delete { d.kept.only_target.iter().map(|r| p.delete(r)).collect() } else { vec![] });
        s.updates.push(if o.update {
            d.kept.different.iter().filter_map(|(r, t, c)| p.update(r, t, c)).collect()
        } else {
            vec![]
        });
        s.inserts.push(if o.insert { d.kept.only_source.iter().map(|r| p.insert(r)).collect() } else { vec![] });
        let written = !s.inserts.last().is_none_or(Vec::is_empty) || !s.updates.last().is_none_or(Vec::is_empty);
        s.sequences.push(if written { p.setvals() } else { vec![] });
    }
    s
}

fn begin(d: Dialect) -> &'static str {
    if d == Dialect::MySql { "START TRANSACTION;" } else { "BEGIN;" }
}

/// Foreign keys checked at COMMIT rather than statement by statement, where the dialect can.
/// Always: even one table can reference itself (an UPDATE pointing at a row inserted later).
fn defer(d: Dialect) -> Option<&'static str> {
    match d {
        Dialect::Postgres => Some("SET CONSTRAINTS ALL DEFERRED;"),
        Dialect::Sqlite => Some("PRAGMA defer_foreign_keys = ON;"),
        Dialect::MySql => None,
    }
}

fn completed(jobs: &[u64]) -> Result<Vec<Arc<Done>>> {
    let done: Vec<Arc<Done>> = jobs.iter().map(|&j| done(j)).collect::<Result<_>>()?;
    if let Some(d) = done.iter().find(|d| !d.complete()) {
        return Err(Error::msg(format!(
            "Not every differing row of {} was kept: save the full script to a file instead",
            d.plan.target_label
        )));
    }
    if done.windows(2).any(|w| w[0].target_conn != w[1].target_conn) {
        return Err(Error::msg("The tables of one sync script must all be on the same target connection"));
    }
    Ok(done)
}

impl Done {
    fn complete(&self) -> bool {
        self.kept.different.len() as u64 == self.counts.different
            && self.kept.only_source.len() as u64 == self.counts.only_source
            && self.kept.only_target.len() as u64 == self.counts.only_target
    }
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SyncScript {
    pub sql: String,
    pub statements: u64,
}

fn section(out: &mut String, title: &str, table: &str, stmts: &[String]) {
    if stmts.is_empty() {
        return;
    }
    out.push_str(&format!("\n-- {} {}: {}\n", comment(title), comment(table), stmts.len()));
    for s in stmts {
        out.push_str(s);
        out.push('\n');
    }
}

/// The sync script of finished comparisons (all on one target), from their kept rows.
pub fn script(jobs: &[u64], o: ScriptOptions, header: &[String]) -> Result<SyncScript> {
    let done = completed(jobs)?;
    let Some(first) = done.first() else { return Ok(SyncScript { sql: String::new(), statements: 0 }) };
    let d = first.plan.target_dialect;
    let s = statements(&done, o);
    let n: usize = [&s.deletes, &s.updates, &s.inserts].iter().map(|c| c.iter().map(Vec::len).sum::<usize>()).sum();
    let mut out = String::new();
    for h in header {
        out.push_str(&format!("-- {}\n", comment(h)));
    }
    if n == 0 {
        return Ok(SyncScript { sql: out, statements: 0 });
    }
    out.push('\n');
    out.push_str(begin(d));
    out.push('\n');
    if let Some(defer) = defer(d) {
        out.push_str(defer);
        out.push('\n');
    }
    for (i, x) in done.iter().enumerate().rev() {
        section(&mut out, "DELETE", &x.plan.target_label, &s.deletes[i]);
    }
    for (i, x) in done.iter().enumerate() {
        section(&mut out, "UPDATE", &x.plan.target_label, &s.updates[i]);
    }
    for (i, x) in done.iter().enumerate() {
        section(&mut out, "INSERT", &x.plan.target_label, &s.inserts[i]);
    }
    for (i, x) in done.iter().enumerate() {
        section(&mut out, "SEQUENCES", &x.plan.target_label, &s.sequences[i]);
    }
    out.push_str("\nCOMMIT;\n");
    Ok(SyncScript { sql: out, statements: n as u64 })
}

/// Runs the sync script on the target in one transaction. Each statement must change exactly
/// one row, otherwise everything is rolled back (the target changed since the comparison).
pub async fn apply(target_conn: &str, tgt: &Session, jobs: &[u64], o: ScriptOptions) -> Result<u64> {
    let done = completed(jobs)?;
    if done.iter().any(|d| d.target_conn != target_conn) {
        return Err(Error::msg("The tables of one sync script must all be on the same target connection"));
    }
    let s = statements(&done, o);
    // (table, statement), in the script's order.
    let mut list: Vec<(&str, String)> = Vec::new();
    for (i, x) in done.iter().enumerate().rev() {
        list.extend(s.deletes[i].iter().map(|q| (x.plan.target_label.as_str(), q.clone())));
    }
    for (i, x) in done.iter().enumerate() {
        list.extend(s.updates[i].iter().map(|q| (x.plan.target_label.as_str(), q.clone())));
    }
    for (i, x) in done.iter().enumerate() {
        list.extend(s.inserts[i].iter().map(|q| (x.plan.target_label.as_str(), q.clone())));
    }
    if list.is_empty() {
        return Ok(0);
    }
    // Run after the rows, without the one-row check.
    let post: Vec<String> = s.sequences.concat();
    let pre = defer(dialect_of(tgt));
    let mismatch = |table: &str, n: u64| {
        Error::msg(format!(
            "A statement on {table} changed {n} rows instead of 1 (the target changed since the comparison?). \
             Nothing was changed: compare again."
        ))
    };
    macro_rules! apply {
        ($pool:expr) => {{
            let mut tx = $pool.begin().await?;
            if let Some(pre) = pre {
                tx.execute(sqlx::raw_sql(pre)).await?;
            }
            let mut total = 0u64;
            for (i, (table, sql)) in list.into_iter().enumerate() {
                let n = tx
                    .execute(sqlx::raw_sql(AssertSqlSafe(sql)))
                    .await
                    .map_err(|e| Error::msg(format!("Statement {} failed: {e}. Nothing was changed.", i + 1)))?
                    .rows_affected();
                if n != 1 {
                    tx.rollback().await?;
                    return Err(mismatch(table, n));
                }
                total += n;
            }
            for sql in post {
                tx.execute(sqlx::raw_sql(AssertSqlSafe(sql)))
                    .await
                    .map_err(|e| Error::msg(format!("Updating a sequence failed: {e}. Nothing was changed.")))?;
            }
            tx.commit().await?;
            total
        }};
    }
    Ok(match &tgt.backend {
        Backend::Sqlite { pool, .. } => apply!(pool),
        Backend::MySql { pool, .. } => apply!(pool),
        Backend::Postgres { pool, .. } => apply!(pool),
        Backend::SqliteSsh(remote) => {
            let offset = pre.is_some() as usize;
            let mut sqls: Vec<String> = pre.map(str::to_owned).into_iter().collect();
            let tables: Vec<&str> = list.iter().map(|(t, _)| *t).collect();
            sqls.extend(list.iter().map(|(_, q)| q.clone()));
            // Only the sync statements' rows: sqlite3 reports a stale count for the PRAGMA before them.
            let mut written = 0u64;
            remote
                .transaction(&sqls, |i, n| {
                    if i < offset {
                        Ok(())
                    } else if n == 1 {
                        written += 1;
                        Ok(())
                    } else {
                        Err(mismatch(tables[i - offset], n).to_string())
                    }
                })
                .await
                .map_err(|(i, e)| match i {
                    Some(_) if e.ends_with("compare again.") => Error::msg(e),
                    Some(i) => Error::msg(format!("Statement {} failed: {e}. Nothing was changed.", i + 1 - offset)),
                    None => Error::msg(format!("{e}. Nothing was changed.")),
                })?;
            written
        }
    })
}

/// Writes the full sync script to a file, comparing the tables again (streamed: for
/// comparisons with more differences than were kept).
pub async fn save_full(
    sessions: &HashMap<String, Arc<Session>>,
    jobs: &[u64],
    o: ScriptOptions,
    header: &[String],
    path: &str,
) -> Result<u64> {
    let done: Vec<Arc<Done>> = jobs.iter().map(|&j| done(j)).collect::<Result<_>>()?;
    let Some(first) = done.first() else { return Ok(0) };
    if done.iter().any(|d| d.target_conn != first.target_conn) {
        return Err(Error::msg("The tables of one sync script must all be on the same target connection"));
    }
    let d = first.plan.target_dialect;
    let dir = std::env::temp_dir().join(format!("rustgrip-sync-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let result = async {
        let mut files: Vec<[std::path::PathBuf; 3]> = Vec::new();
        let mut sequences: Vec<(String, Vec<String>)> = Vec::new();
        let mut total = 0u64;
        for (i, x) in done.iter().enumerate() {
            let paths = ["d", "u", "i"].map(|c| dir.join(format!("{i}-{c}.sql")));
            let mut w = paths
                .iter()
                .map(|p| std::fs::File::create(p).map(std::io::BufWriter::new))
                .collect::<std::io::Result<Vec<_>>>()?;
            let get = |id: &str| sessions.get(id).cloned().ok_or_else(|| Error::msg("Not connected"));
            let (src, tgt) = (get(&x.source_conn)?, get(&x.target_conn)?);
            let plan = Plan::new(&src, &tgt, &x.request).await?;
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let job = Job {
                cancel: cancel_tx,
                source_read: Default::default(),
                target_read: Default::default(),
                done: Default::default(),
            };
            let mut label = [false; 3];
            let mut setvals = Vec::new();
            run(&plan, &x.request, src, tgt, &job, cancel_rx, |diff| {
                let (k, line) = match diff {
                    Diff::OnlyTarget(t) if o.delete => (0, Some(plan.delete(&t))),
                    Diff::Changed(s, t, c) if o.update => (1, plan.update(&s, &t, &c)),
                    Diff::OnlySource(s) if o.insert => (2, Some(plan.insert(&s))),
                    _ => return Ok(()),
                };
                if let Some(line) = line {
                    if !label[k] {
                        let title = ["DELETE", "UPDATE", "INSERT"][k];
                        writeln!(w[k], "\n-- {} {}", title, comment(&plan.target_label))?;
                        label[k] = true;
                    }
                    writeln!(w[k], "{line}")?;
                    total += 1;
                }
                Ok(())
            })
            .await?;
            if label[1] || label[2] {
                setvals.extend(plan.setvals());
            }
            for f in &mut w {
                f.flush()?;
            }
            files.push(paths);
            sequences.push((plan.target_label.clone(), setvals));
        }
        let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
        for h in header {
            writeln!(out, "-- {}", comment(h))?;
        }
        writeln!(out, "\n{}", begin(d))?;
        if let Some(defer) = defer(d) {
            writeln!(out, "{defer}")?;
        }
        let order: Vec<(usize, usize)> = (0..files.len())
            .rev()
            .map(|i| (i, 0))
            .chain((0..files.len()).map(|i| (i, 1)))
            .chain((0..files.len()).map(|i| (i, 2)))
            .collect();
        for (i, k) in order {
            std::io::copy(&mut std::fs::File::open(&files[i][k])?, &mut out)?;
        }
        for (table, stmts) in &sequences {
            let mut text = String::new();
            section(&mut text, "SEQUENCES", table, stmts);
            out.write_all(text.as_bytes())?;
        }
        writeln!(out, "\nCOMMIT;")?;
        out.flush()?;
        Ok::<u64, Error>(total)
    }
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    result
}

#[cfg(test)]
#[path = "datacmp_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "datacmp_live_tests.rs"]
mod live_tests;
