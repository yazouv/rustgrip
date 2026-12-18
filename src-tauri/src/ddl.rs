//! Creation SQL of a table or view: the DDL view, and the structure of Postgres dumps.
//! Child module of `db` (like `transfer`), so it can reach the session's pools.
//!
//! Names only go into catalog queries as bound parameters. The SQL written back uses
//! `quote_ansi` / `quote_mysql` for identifiers and `lit` for string literals; what the
//! server renders itself (`format_type`, `pg_get_constraintdef`, `pg_get_indexdef`,
//! `pg_get_viewdef`, `SHOW CREATE ...`, SQLite's stored `sql`) is already valid SQL.

use super::*;

/// SQL string literal for text we write ourselves (comments, sequence names).
/// Standard SQL: only the quote is special (Postgres has `standard_conforming_strings`
/// on by default since 9.1, so a backslash is an ordinary character).
pub(super) fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Statements as a script: one per paragraph, each ending with `;`.
pub(super) fn script(statements: &[String]) -> String {
    statements
        .iter()
        .map(|s| format!("{};\n", s.trim_end().trim_end_matches(';').trim_end()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The index of a partitioned table as `pg_get_indexdef` renders it, `CREATE INDEX name ON ONLY
/// parent ...`, made to create the partitions' indexes too: `CREATE INDEX name ON parent ...`.
/// The name is skipped as an identifier, so ` ON ONLY ` inside a quoted name is left alone.
pub(super) fn cascade_index(def: &str) -> String {
    let Some(at) = def.find("INDEX ").map(|i| i + "INDEX ".len()) else { return def.to_owned() };
    let rest = &def[at..];
    let name_len = if rest.starts_with('"') {
        let b = rest.as_bytes();
        let mut j = 1;
        loop {
            match b.get(j) {
                Some(b'"') if b.get(j + 1) == Some(&b'"') => j += 2,
                Some(b'"') => break j + 1,
                Some(_) => j += 1,
                None => return def.to_owned(),
            }
        }
    } else {
        rest.find(' ').unwrap_or(rest.len())
    };
    match rest[name_len..].strip_prefix(" ON ONLY ") {
        Some(tail) => format!("{}{} ON {tail}", &def[..at], &rest[..name_len]),
        None => def.to_owned(),
    }
}

/// One column, as read from `pg_attribute`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PgColumn {
    pub name: String,
    /// `format_type()`: already SQL, quoted and qualified by the server.
    pub data_type: String,
    pub not_null: bool,
    /// `pg_get_expr()` of the default, or of the generation expression.
    pub default: Option<String>,
    /// `attidentity`: `a` (always), `d` (by default) or empty.
    pub identity: String,
    /// `attgenerated`: `s` (stored), `v` (virtual, Postgres 18) or empty.
    pub generated: String,
    /// Collation other than the type's default: (schema, name).
    pub collation: Option<(String, String)>,
    pub comment: Option<String>,
    /// Comes only from a parent table (`attislocal` false): the child's CREATE leaves it out.
    pub inherited: bool,
}

/// A table constraint: `kind` is `contype` (p, u, c, f, x), `definition` is `pg_get_constraintdef()`.
#[derive(Debug, Clone, PartialEq)]
pub struct PgConstraint {
    pub name: String,
    pub kind: String,
    pub definition: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PgSeqUse {
    /// Named in a column default (`nextval(...)`), not owned by the column.
    Default,
    /// Named in a column default and owned by it (`serial`).
    Owned,
    /// Behind an identity column: created with the column itself.
    Identity,
}

/// Options of a sequence, from `pg_sequence`. Numbers are parsed, so only numbers reach the SQL.
#[derive(Debug, Clone, PartialEq)]
pub struct PgSeqOptions {
    /// `smallint`, `integer` or `bigint`.
    pub data_type: String,
    pub start: i64,
    pub increment: i64,
    pub min: i64,
    pub max: i64,
    pub cache: i64,
    pub cycle: bool,
}

impl PgSeqOptions {
    /// From 7 cells starting at `at`: type, start, increment, min, max, cache, cycle (`YES` / `NO`).
    pub fn from_cells(r: &[Option<String>], at: usize) -> Option<Self> {
        let num = |i: usize| cell(r, at + i).and_then(|v| v.parse::<i64>().ok());
        let data_type = cell(r, at)?;
        if !matches!(data_type.as_str(), "smallint" | "integer" | "bigint") {
            return None;
        }
        Some(PgSeqOptions {
            data_type,
            start: num(1)?,
            increment: num(2)?,
            min: num(3)?,
            max: num(4)?,
            cache: num(5)?,
            cycle: cell(r, at + 6).as_deref() == Some("YES"),
        })
    }

    /// The options that differ from what `CREATE SEQUENCE` (with `with_type`: `AS bigint`) or an
    /// identity column of that type would pick, e.g. `START WITH 100 INCREMENT BY 5`.
    pub fn sql(&self, with_type: bool) -> String {
        let (type_min, type_max) = match self.data_type.as_str() {
            "smallint" => (i16::MIN as i64, i16::MAX as i64),
            "integer" => (i32::MIN as i64, i32::MAX as i64),
            _ => (i64::MIN, i64::MAX),
        };
        let up = self.increment > 0;
        let (min, max) = if up { (1, type_max) } else { (type_min, -1) };
        let start = if up { self.min } else { self.max };
        let mut out = Vec::new();
        if with_type && self.data_type != "bigint" {
            out.push(format!("AS {}", self.data_type));
        }
        if self.start != start {
            out.push(format!("START WITH {}", self.start));
        }
        if self.increment != 1 {
            out.push(format!("INCREMENT BY {}", self.increment));
        }
        if self.min != min {
            out.push(format!("MINVALUE {}", self.min));
        }
        if self.max != max {
            out.push(format!("MAXVALUE {}", self.max));
        }
        if self.cache != 1 {
            out.push(format!("CACHE {}", self.cache));
        }
        if self.cycle {
            out.push("CYCLE".into());
        }
        out.join(" ")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PgSequence {
    pub column: String,
    pub schema: String,
    pub name: String,
    pub usage: PgSeqUse,
    /// Current value; `None` when never used or not readable.
    pub last_value: Option<i64>,
    /// `None` when not readable: the sequence is then created with the defaults.
    pub options: Option<PgSeqOptions>,
}

impl PgSequence {
    pub fn qualified(&self) -> String {
        format!("{}.{}", quote_ansi(&self.schema), quote_ansi(&self.name))
    }

    /// `CREATE SEQUENCE IF NOT EXISTS` with its options.
    pub fn create(&self) -> String {
        let options = self.options.as_ref().map(|o| o.sql(true)).filter(|o| !o.is_empty());
        let options = options.map(|o| format!(" {o}")).unwrap_or_default();
        format!("CREATE SEQUENCE IF NOT EXISTS {}{options}", self.qualified())
    }
}

/// A table or view of a Postgres schema, read from the catalogs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PgRelation {
    pub schema: String,
    pub name: String,
    /// `relkind`: r (table), p (partitioned table), v (view), m (materialized view), f (foreign table).
    pub kind: String,
    pub unlogged: bool,
    /// `pg_get_viewdef()` for views.
    pub view_def: Option<String>,
    /// A materialized view holds rows (`relispopulated`); otherwise it's created `WITH NO DATA`.
    pub populated: bool,
    /// `pg_get_partkeydef()` of a partitioned table, e.g. `RANGE (at)`.
    pub partition_key: Option<String>,
    /// A partition: its parent (schema, name) and bound (`FOR VALUES ...` or `DEFAULT`).
    pub partition_of: Option<(String, String)>,
    pub partition_bound: Option<String>,
    /// Parents of a table created with `INHERITS`, in order.
    pub inherits: Vec<(String, String)>,
    pub comment: Option<String>,
    pub columns: Vec<PgColumn>,
    pub constraints: Vec<PgConstraint>,
    /// `pg_get_indexdef()` of the indexes that don't back a constraint.
    pub indexes: Vec<String>,
    /// `pg_get_triggerdef()` of the user triggers.
    pub triggers: Vec<String>,
    pub sequences: Vec<PgSequence>,
}

type Rows = Vec<Vec<Option<String>>>;

fn cell(r: &[Option<String>], i: usize) -> Option<String> {
    r.get(i).cloned().flatten()
}

impl PgRelation {
    /// Builds the relation from the rows of the catalog queries below (`PG_REL`, `PG_COLUMNS`, ...).
    #[allow(clippy::too_many_arguments)]
    pub fn from_rows(
        schema: &str,
        name: &str,
        rel: &[Option<String>],
        columns: Rows,
        constraints: Rows,
        indexes: Rows,
        triggers: Rows,
        sequences: Rows,
        parents: Rows,
    ) -> Self {
        let first = |rows: Rows| rows.into_iter().filter_map(|r| cell(&r, 0)).collect::<Vec<String>>();
        let kind = cell(rel, 0).unwrap_or_else(|| "r".into());
        let mut parents: Vec<(String, String)> = parents.iter().filter_map(|r| cell(r, 0).zip(cell(r, 1))).collect();
        let partition_bound = cell(rel, 5).filter(|_| !parents.is_empty());
        let partition_of = partition_bound.as_ref().map(|_| parents.remove(0));
        let mut indexes = first(indexes);
        if kind == "p" {
            indexes = indexes.iter().map(|d| cascade_index(d)).collect();
        }
        let mut rel = PgRelation {
            schema: schema.to_owned(),
            name: name.to_owned(),
            unlogged: cell(rel, 1).as_deref() == Some("u"),
            comment: cell(rel, 2),
            view_def: cell(rel, 3),
            partition_key: cell(rel, 4),
            partition_bound,
            partition_of,
            inherits: parents,
            populated: cell(rel, 6).as_deref() != Some("NO"),
            kind,
            columns: columns
                .iter()
                .map(|r| PgColumn {
                    name: cell(r, 0).unwrap_or_default(),
                    data_type: cell(r, 1).unwrap_or_default(),
                    not_null: cell(r, 2).as_deref() == Some("YES"),
                    default: cell(r, 3),
                    identity: cell(r, 4).unwrap_or_default(),
                    generated: cell(r, 5).unwrap_or_default(),
                    collation: cell(r, 6).zip(cell(r, 7)),
                    comment: cell(r, 8),
                    inherited: cell(r, 9).as_deref() == Some("NO"),
                })
                .collect(),
            constraints: constraints
                .iter()
                .map(|r| PgConstraint {
                    name: cell(r, 0).unwrap_or_default(),
                    kind: cell(r, 1).unwrap_or_default(),
                    definition: cell(r, 2).unwrap_or_default(),
                })
                .collect(),
            indexes,
            triggers: first(triggers),
            sequences: sequences
                .iter()
                .map(|r| PgSequence {
                    column: cell(r, 0).unwrap_or_default(),
                    schema: cell(r, 1).unwrap_or_default(),
                    name: cell(r, 2).unwrap_or_default(),
                    usage: match cell(r, 3).as_deref() {
                        Some("identity") => PgSeqUse::Identity,
                        Some("owned") => PgSeqUse::Owned,
                        _ => PgSeqUse::Default,
                    },
                    // Parsed, so only a number ever reaches the SQL written with it.
                    last_value: cell(r, 4).and_then(|v| v.parse().ok()),
                    options: PgSeqOptions::from_cells(r, 5),
                })
                .collect(),
        };
        // An inherited column's sequence (a parent's serial) is created and set with the parent.
        let inherited: Vec<String> = rel.columns.iter().filter(|c| c.inherited).map(|c| c.name.clone()).collect();
        rel.sequences.retain(|s| !inherited.contains(&s.column));
        rel
    }

    pub fn qualified(&self) -> String {
        format!("{}.{}", quote_ansi(&self.schema), quote_ansi(&self.name))
    }

    pub fn is_view(&self) -> bool {
        matches!(self.kind.as_str(), "v" | "m")
    }

    /// Options of the identity sequence behind a column.
    fn identity_options(&self, column: &str) -> Option<&PgSeqOptions> {
        let s = self.sequences.iter().find(|s| s.usage == PgSeqUse::Identity && s.column == column)?;
        s.options.as_ref()
    }

    fn column_sql(c: &PgColumn, identity: Option<&PgSeqOptions>) -> String {
        let mut s = format!("{} {}", quote_ansi(&c.name), c.data_type);
        if let Some((schema, name)) = &c.collation {
            s += &format!(" COLLATE {}.{}", quote_ansi(schema), quote_ansi(name));
        }
        let expr = c.default.as_deref().unwrap_or_default();
        match (c.generated.as_str(), c.identity.as_str()) {
            ("s", _) => s += &format!(" GENERATED ALWAYS AS ({expr}) STORED"),
            ("v", _) => s += &format!(" GENERATED ALWAYS AS ({expr}) VIRTUAL"),
            (_, "a" | "d") => {
                s += if c.identity == "a" {
                    " GENERATED ALWAYS AS IDENTITY"
                } else {
                    " GENERATED BY DEFAULT AS IDENTITY"
                };
                if let Some(o) = identity.map(|o| o.sql(false)).filter(|o| !o.is_empty()) {
                    s += &format!(" ({o})");
                }
            }
            _ if !expr.is_empty() => s += &format!(" DEFAULT {expr}"),
            _ => {}
        }
        if c.not_null {
            s += " NOT NULL";
        }
        s
    }

    /// Sequences the column defaults need, each once (identity sequences come with their column).
    fn default_sequences(&self) -> Vec<&PgSequence> {
        let mut out: Vec<&PgSequence> = Vec::new();
        for s in self.sequences.iter().filter(|s| s.usage != PgSeqUse::Identity) {
            if !out.iter().any(|o| o.schema == s.schema && o.name == s.name) {
                out.push(s);
            }
        }
        out
    }

    /// The sequences (in any schema) the column defaults use, created with the table.
    pub fn default_sequence_names(&self) -> Vec<(String, String)> {
        self.default_sequences().iter().map(|s| (s.schema.clone(), s.name.clone())).collect()
    }

    /// CREATE statements: the sequences the defaults use, the table with its columns and
    /// constraints (foreign keys too when `with_fks`), then `OWNED BY` for serial sequences.
    /// A partition is `CREATE TABLE ... PARTITION OF parent FOR VALUES ...` (its columns come
    /// from the parent), a child table lists its own columns and `INHERITS` the others.
    /// A view is one CREATE VIEW.
    pub fn create(&self, with_fks: bool) -> Vec<String> {
        if self.is_view() {
            let def = self.view_def.as_deref().unwrap_or_default().trim().trim_end_matches(';').trim_end();
            if self.kind == "m" {
                let data = if self.populated { "" } else { "\nWITH NO DATA" };
                return vec![format!("CREATE MATERIALIZED VIEW {} AS\n{def}{data}", self.qualified())];
            }
            return vec![format!("CREATE VIEW {} AS\n{def}", self.qualified())];
        }
        let mut out: Vec<String> = self.default_sequences().iter().map(|s| s.create()).collect();
        let partition = self.partition_of.as_ref().zip(self.partition_bound.as_ref());
        let mut lines: Vec<String> = match partition {
            Some(_) => vec![],
            None => self
                .columns
                .iter()
                .filter(|c| !c.inherited)
                .map(|c| Self::column_sql(c, self.identity_options(&c.name)))
                .collect(),
        };
        lines.extend(
            self.constraints
                .iter()
                .filter(|c| with_fks || c.kind != "f")
                .map(|c| format!("CONSTRAINT {} {}", quote_ansi(&c.name), c.definition)),
        );
        let unlogged = if self.unlogged { "UNLOGGED " } else { "" };
        let q = |(s, n): &(String, String)| format!("{}.{}", quote_ansi(s), quote_ansi(n));
        let mut sql = match partition {
            Some((parent, bound)) => {
                let body =
                    if lines.is_empty() { String::new() } else { format!(" (\n    {}\n)", lines.join(",\n    ")) };
                format!("CREATE {unlogged}TABLE {} PARTITION OF {}{body}\n{bound}", self.qualified(), q(parent))
            }
            None => {
                let body =
                    if lines.is_empty() { "()".to_owned() } else { format!("(\n    {}\n)", lines.join(",\n    ")) };
                format!("CREATE {unlogged}TABLE {} {body}", self.qualified())
            }
        };
        if !self.inherits.is_empty() {
            sql += &format!("\nINHERITS ({})", self.inherits.iter().map(q).collect::<Vec<_>>().join(", "));
        }
        if let Some(key) = &self.partition_key {
            sql += &format!("\nPARTITION BY {key}");
        }
        out.push(sql);
        out.extend(self.default_sequences().iter().filter(|s| s.usage == PgSeqUse::Owned).map(|s| {
            format!(
                "ALTER SEQUENCE {}.{} OWNED BY {}.{}",
                quote_ansi(&s.schema),
                quote_ansi(&s.name),
                self.qualified(),
                quote_ansi(&s.column)
            )
        }));
        out
    }

    /// Foreign keys as `ALTER TABLE ... ADD CONSTRAINT`, to run once every table exists.
    pub fn foreign_keys(&self) -> Vec<String> {
        self.constraints
            .iter()
            .filter(|c| c.kind == "f")
            .map(|c| {
                format!("ALTER TABLE {} ADD CONSTRAINT {} {}", self.qualified(), quote_ansi(&c.name), c.definition)
            })
            .collect()
    }

    /// COMMENT ON the relation and its columns.
    pub fn comments(&self) -> Vec<String> {
        let what = match self.kind.as_str() {
            "v" => "VIEW",
            "m" => "MATERIALIZED VIEW",
            "f" => "FOREIGN TABLE",
            _ => "TABLE",
        };
        let mut out: Vec<String> =
            self.comment.iter().map(|c| format!("COMMENT ON {what} {} IS {}", self.qualified(), lit(c))).collect();
        out.extend(self.columns.iter().filter_map(|col| {
            col.comment
                .as_ref()
                .map(|c| format!("COMMENT ON COLUMN {}.{} IS {}", self.qualified(), quote_ansi(&col.name), lit(c)))
        }));
        out
    }

    /// `setval` for each sequence with a value, so new rows continue after the restored ones.
    pub fn sequence_values(&self) -> Vec<String> {
        let mut out = Vec::new();
        for s in &self.sequences {
            let Some(v) = s.last_value else { continue };
            let seq = if s.usage == PgSeqUse::Identity {
                // The identity sequence gets a new name when the column is created: look it up.
                format!("pg_get_serial_sequence({}, {})", lit(&self.qualified()), lit(&s.column))
            } else {
                lit(&format!("{}.{}", quote_ansi(&s.schema), quote_ansi(&s.name)))
            };
            let sql = format!("SELECT pg_catalog.setval({seq}, {v}, true)");
            if !out.contains(&sql) {
                out.push(sql);
            }
        }
        out
    }

    /// Whole creation script for the DDL view.
    pub fn ddl(&self) -> String {
        let mut all = self.create(true);
        all.extend(self.indexes.iter().cloned());
        all.extend(self.triggers.iter().cloned());
        all.extend(self.comments());
        script(&all)
    }
}

// Catalog queries for one relation: $1 = schema, $2 = name. Generated columns need Postgres 12+.
const PG_REL: &str = "SELECT c.relkind::text, c.relpersistence::text, obj_description(c.oid, 'pg_class'), \
       CASE WHEN c.relkind IN ('v', 'm') THEN pg_get_viewdef(c.oid, true) END, \
       CASE WHEN c.relkind = 'p' THEN pg_get_partkeydef(c.oid) END, \
       CASE WHEN c.relispartition THEN pg_get_expr(c.relpartbound, c.oid) END, \
       CASE WHEN c.relispopulated THEN 'YES' ELSE 'NO' END \
     FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
     WHERE n.nspname = $1 AND c.relname = $2";

const PG_COLUMNS: &str = "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), \
       CASE WHEN a.attnotnull THEN 'YES' ELSE 'NO' END, pg_get_expr(d.adbin, d.adrelid), \
       a.attidentity::text, a.attgenerated::text, cn.nspname::text, co.collname::text, \
       col_description(c.oid, a.attnum), CASE WHEN a.attislocal THEN 'YES' ELSE 'NO' END \
     FROM pg_attribute a \
     JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
     JOIN pg_type ty ON ty.oid = a.atttypid \
     LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
     LEFT JOIN pg_collation co ON co.oid = a.attcollation AND a.attcollation <> ty.typcollation \
     LEFT JOIN pg_namespace cn ON cn.oid = co.collnamespace \
     WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped \
     ORDER BY a.attnum";

// NOT NULL comes from the columns (Postgres 18 also lists it here as 'n'); inherited ones are left out.
const PG_CONSTRAINTS: &str = "SELECT co.conname::text, co.contype::text, pg_get_constraintdef(co.oid) \
     FROM pg_constraint co \
     JOIN pg_class c ON c.oid = co.conrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
     WHERE n.nspname = $1 AND c.relname = $2 AND co.contype IN ('p', 'u', 'c', 'f', 'x') AND co.conislocal \
     ORDER BY CASE co.contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 WHEN 'x' THEN 2 WHEN 'c' THEN 3 ELSE 4 END, co.conname";

// Indexes behind a primary key / unique / exclusion constraint come with the constraint, and
// a partition's indexes attached to its parent's come with the parent's.
const PG_INDEXES: &str = "SELECT pg_get_indexdef(i.indexrelid) \
     FROM pg_index i \
     JOIN pg_class c ON c.oid = i.indrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
     JOIN pg_class ic ON ic.oid = i.indexrelid \
     WHERE n.nspname = $1 AND c.relname = $2 \
       AND NOT EXISTS (SELECT 1 FROM pg_constraint co WHERE co.conindid = i.indexrelid \
         AND co.conrelid = i.indrelid AND co.contype IN ('p', 'u', 'x')) \
       AND NOT EXISTS (SELECT 1 FROM pg_inherits ih WHERE ih.inhrelid = i.indexrelid) \
     ORDER BY ic.relname";

// A partition's copies of its parent's triggers (`tgparentid`, Postgres 13+) come with the parent's.
const PG_TRIGGERS: &str = "SELECT pg_get_triggerdef(tg.oid, true) \
     FROM pg_trigger tg \
     JOIN pg_class c ON c.oid = tg.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
     WHERE n.nspname = $1 AND c.relname = $2 AND NOT tg.tgisinternal \
       AND coalesce(to_jsonb(tg) ->> 'tgparentid', '0') = '0' \
     ORDER BY tg.tgname";

// Parents (pg_inherits): the partitioned table of a partition, or the INHERITS list.
const PG_PARENTS: &str = "SELECT pn.nspname::text, p.relname::text \
     FROM pg_inherits i \
     JOIN pg_class c ON c.oid = i.inhrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
     JOIN pg_class p ON p.oid = i.inhparent JOIN pg_namespace pn ON pn.oid = p.relnamespace \
     WHERE n.nspname = $1 AND c.relname = $2 ORDER BY i.inhseqno";

/// The `last_value` of sequence `s`, read as the pg_sequences view does it (NULL without the
/// privilege, or never used) but for that sequence only: the view computes it for every sequence
/// of the database, and fails when another session drops one meanwhile.
macro_rules! pg_last_value {
    () => {
        "CASE WHEN has_sequence_privilege(s.oid, 'SELECT,USAGE') THEN pg_sequence_last_value(s.oid)::text END"
    };
}
pub(crate) use pg_last_value;

// Sequences behind the columns: named in a default (owned by the column for serial), or identity;
// with their options (see `PgSeqOptions::from_cells`).
const PG_SEQUENCES: &str = concat!(
    "SELECT a.attname::text, sn.nspname::text, s.relname::text, \
       CASE WHEN EXISTS (SELECT 1 FROM pg_depend o WHERE o.classid = 'pg_class'::regclass AND o.objid = s.oid \
         AND o.refclassid = 'pg_class'::regclass AND o.refobjid = c.oid AND o.refobjsubid = a.attnum \
         AND o.deptype = 'a') THEN 'owned' ELSE 'default' END, ",
    pg_last_value!(),
    ", format_type(q.seqtypid, NULL), q.seqstart::text, q.seqincrement::text, \
       q.seqmin::text, q.seqmax::text, q.seqcache::text, CASE WHEN q.seqcycle THEN 'YES' ELSE 'NO' END \
     FROM pg_attrdef d \
     JOIN pg_class c ON c.oid = d.adrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
     JOIN pg_attribute a ON a.attrelid = d.adrelid AND a.attnum = d.adnum \
     JOIN pg_depend dep ON dep.classid = 'pg_attrdef'::regclass AND dep.objid = d.oid \
       AND dep.refclassid = 'pg_class'::regclass \
     JOIN pg_class s ON s.oid = dep.refobjid AND s.relkind = 'S' \
     JOIN pg_namespace sn ON sn.oid = s.relnamespace \
     LEFT JOIN pg_sequence q ON q.seqrelid = s.oid \
     WHERE n.nspname = $1 AND c.relname = $2 AND a.attgenerated = '' \
     UNION ALL \
     SELECT a.attname::text, sn.nspname::text, s.relname::text, 'identity', ",
    pg_last_value!(),
    ", format_type(q.seqtypid, NULL), q.seqstart::text, q.seqincrement::text, \
       q.seqmin::text, q.seqmax::text, q.seqcache::text, CASE WHEN q.seqcycle THEN 'YES' ELSE 'NO' END \
     FROM pg_attribute a \
     JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
     JOIN pg_depend dep ON dep.classid = 'pg_class'::regclass AND dep.refclassid = 'pg_class'::regclass \
       AND dep.refobjid = c.oid AND dep.refobjsubid = a.attnum AND dep.deptype = 'i' \
     JOIN pg_class s ON s.oid = dep.objid AND s.relkind = 'S' \
     JOIN pg_namespace sn ON sn.oid = s.relnamespace \
     LEFT JOIN pg_sequence q ON q.seqrelid = s.oid \
     WHERE n.nspname = $1 AND c.relname = $2 AND a.attidentity <> '' \
     ORDER BY 1, 2, 3"
);

impl Session {
    /// Creation SQL of a table or view, for the DDL view.
    pub async fn table_ddl(&self, ns: &str, table: &str) -> Result<String> {
        let statements = match &self.backend {
            Backend::Sqlite { .. } | Backend::SqliteSsh(_) => self.sqlite_ddl(ns, table).await?,
            Backend::MySql { .. } => self.mysql_ddl(ns, table).await?,
            Backend::Postgres { .. } => return Ok(self.pg_relation(ns, table).await?.ddl()),
        };
        if statements.is_empty() {
            return Err(Error::msg("No such table or view"));
        }
        Ok(script(&statements))
    }

    /// The stored `sql` of a SQLite table or view, then its indexes and triggers.
    pub(super) async fn sqlite_ddl(&self, ns: &str, table: &str) -> Result<Vec<String>> {
        // Schema names can't be bound, so quote them as identifiers; the table name is bound.
        let sql = format!(
            "SELECT sql FROM {}.sqlite_master WHERE tbl_name = ? AND sql IS NOT NULL \
             ORDER BY CASE type WHEN 'index' THEN 1 WHEN 'trigger' THEN 2 ELSE 0 END, rowid",
            quote_ansi(ns)
        );
        match &self.backend {
            Backend::Sqlite { pool, .. } => {
                Ok(sqlx::query_scalar(AssertSqlSafe(sql)).bind(table).fetch_all(pool).await?)
            }
            Backend::SqliteSsh(remote) => Ok(remote
                .query_text(&sql, &[table])
                .await?
                .into_iter()
                .filter_map(|r| r.into_iter().next().flatten())
                .collect()),
            _ => Ok(vec![]),
        }
    }

    /// `SHOW CREATE TABLE` / `SHOW CREATE VIEW`.
    async fn mysql_ddl(&self, ns: &str, table: &str) -> Result<Vec<String>> {
        let kind = self
            .meta_strings(
                "SELECT TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
                &[ns, table],
            )
            .await?;
        let Some(kind) = kind.into_iter().next().and_then(|r| r.into_iter().next().flatten()) else {
            return Ok(vec![]);
        };
        let what = if kind.to_uppercase().contains("VIEW") { "VIEW" } else { "TABLE" };
        // SHOW takes no parameters: the name is quoted as an identifier.
        let rows = self.meta_dynamic(format!("SHOW CREATE {what} {}", self.qualified(ns, table))).await?;
        let mut out: Vec<String> =
            rows.into_iter().next().and_then(|r| r.into_iter().nth(1).flatten()).into_iter().collect();
        if what == "TABLE" {
            out.extend(self.mysql_triggers(ns, Some(table)).await?);
        }
        Ok(out)
    }

    /// `CREATE TRIGGER` statements of a MySQL / MariaDB table, or of the whole schema when
    /// `table` is None, in the order they fire.
    pub(super) async fn mysql_triggers(&self, ns: &str, table: Option<&str>) -> Result<Vec<String>> {
        let t = table.unwrap_or("");
        let rows = self
            .meta_strings(
                "SELECT TRIGGER_NAME, ACTION_TIMING, EVENT_MANIPULATION, EVENT_OBJECT_TABLE, ACTION_STATEMENT \
                 FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = ? AND (EVENT_OBJECT_TABLE = ? OR ? = '') \
                 ORDER BY EVENT_OBJECT_TABLE, ACTION_TIMING, EVENT_MANIPULATION, ACTION_ORDER",
                &[ns, t, t],
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let get = |i: usize| r.get(i).cloned().flatten().unwrap_or_default();
                format!(
                    "CREATE TRIGGER {} {} {} ON {} FOR EACH ROW {}",
                    quote_mysql(&get(0)),
                    get(1),
                    get(2),
                    quote_mysql(&get(3)),
                    get(4).trim_end().trim_end_matches(';').trim_end()
                )
            })
            .collect())
    }

    /// Reads a Postgres table or view from the catalogs.
    pub(super) async fn pg_relation(&self, ns: &str, table: &str) -> Result<PgRelation> {
        let binds = [ns, table];
        let rel = self.meta_strings(PG_REL, &binds).await?;
        let Some(rel) = rel.into_iter().next() else { return Err(Error::msg("No such table or view")) };
        Ok(PgRelation::from_rows(
            ns,
            table,
            &rel,
            self.meta_strings(PG_COLUMNS, &binds).await?,
            self.meta_strings(PG_CONSTRAINTS, &binds).await?,
            self.meta_strings(PG_INDEXES, &binds).await?,
            self.meta_strings(PG_TRIGGERS, &binds).await?,
            self.meta_strings(PG_SEQUENCES, &binds).await?,
            self.meta_strings(PG_PARENTS, &binds).await?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(cells: &[Option<&str>]) -> Vec<Option<String>> {
        cells.iter().map(|c| c.map(str::to_owned)).collect()
    }

    /// Catalog rows as the queries above return them for:
    /// CREATE TABLE app."Order" (id bigint GENERATED ALWAYS AS IDENTITY, n serial, customer_id int NOT NULL
    ///   REFERENCES app.customer, label text COLLATE "C" DEFAULT 'x', total numeric(10,2),
    ///   doubled numeric GENERATED ALWAYS AS (total * 2) STORED, CHECK (total >= 0));
    fn order_table() -> PgRelation {
        PgRelation::from_rows(
            "app",
            "Order",
            &row(&[Some("r"), Some("p"), Some("Customer's orders"), None]),
            vec![
                row(&[Some("id"), Some("bigint"), Some("YES"), None, Some("a"), Some(""), None, None, None]),
                row(&[
                    Some("n"),
                    Some("integer"),
                    Some("YES"),
                    Some("nextval('app.\"Order_n_seq\"'::regclass)"),
                    Some(""),
                    Some(""),
                    None,
                    None,
                    None,
                ]),
                row(&[Some("customer_id"), Some("integer"), Some("YES"), None, Some(""), Some(""), None, None, None]),
                row(&[
                    Some("label"),
                    Some("text"),
                    Some("NO"),
                    Some("'x'::text"),
                    Some(""),
                    Some(""),
                    Some("pg_catalog"),
                    Some("C"),
                    Some("Shown on the invoice"),
                ]),
                row(&[Some("total"), Some("numeric(10,2)"), Some("NO"), None, Some(""), Some(""), None, None, None]),
                row(&[
                    Some("doubled"),
                    Some("numeric"),
                    Some("NO"),
                    Some("(total * (2)::numeric)"),
                    Some(""),
                    Some("s"),
                    None,
                    None,
                    None,
                ]),
            ],
            vec![
                row(&[Some("Order_pkey"), Some("p"), Some("PRIMARY KEY (id)")]),
                row(&[Some("Order_total_check"), Some("c"), Some("CHECK ((total >= (0)::numeric))")]),
                row(&[
                    Some("Order_customer_id_fkey"),
                    Some("f"),
                    Some("FOREIGN KEY (customer_id) REFERENCES app.customer(id) ON DELETE CASCADE"),
                ]),
            ],
            vec![row(&[Some("CREATE INDEX order_label ON app.\"Order\" USING btree (label)")])],
            vec![],
            vec![
                row(&[
                    Some("id"),
                    Some("app"),
                    Some("Order_id_seq"),
                    Some("identity"),
                    Some("42"),
                    Some("bigint"),
                    Some("100"),
                    Some("5"),
                    Some("1"),
                    Some("9223372036854775807"),
                    Some("1"),
                    Some("NO"),
                ]),
                row(&[
                    Some("n"),
                    Some("app"),
                    Some("Order_n_seq"),
                    Some("owned"),
                    Some("7"),
                    Some("integer"),
                    Some("1"),
                    Some("1"),
                    Some("1"),
                    Some("2147483647"),
                    Some("1"),
                    Some("NO"),
                ]),
            ],
            vec![],
        )
    }

    #[test]
    fn pg_create_table() {
        let t = order_table();
        assert_eq!(
            t.create(true),
            [
                "CREATE SEQUENCE IF NOT EXISTS \"app\".\"Order_n_seq\" AS integer",
                "CREATE TABLE \"app\".\"Order\" (\n    \
                 \"id\" bigint GENERATED ALWAYS AS IDENTITY (START WITH 100 INCREMENT BY 5) NOT NULL,\n    \
                 \"n\" integer DEFAULT nextval('app.\"Order_n_seq\"'::regclass) NOT NULL,\n    \
                 \"customer_id\" integer NOT NULL,\n    \
                 \"label\" text COLLATE \"pg_catalog\".\"C\" DEFAULT 'x'::text,\n    \
                 \"total\" numeric(10,2),\n    \
                 \"doubled\" numeric GENERATED ALWAYS AS ((total * (2)::numeric)) STORED,\n    \
                 CONSTRAINT \"Order_pkey\" PRIMARY KEY (id),\n    \
                 CONSTRAINT \"Order_total_check\" CHECK ((total >= (0)::numeric)),\n    \
                 CONSTRAINT \"Order_customer_id_fkey\" FOREIGN KEY (customer_id) REFERENCES app.customer(id) ON DELETE CASCADE\n)",
                "ALTER SEQUENCE \"app\".\"Order_n_seq\" OWNED BY \"app\".\"Order\".\"n\"",
            ]
        );
        // For dumps: foreign keys come later, as ALTER TABLE.
        assert!(!t.create(false)[1].contains("FOREIGN KEY"));
        assert_eq!(
            t.foreign_keys(),
            ["ALTER TABLE \"app\".\"Order\" ADD CONSTRAINT \"Order_customer_id_fkey\" FOREIGN KEY (customer_id) \
              REFERENCES app.customer(id) ON DELETE CASCADE"]
        );
    }

    #[test]
    fn pg_comments_and_sequence_values() {
        let t = order_table();
        assert_eq!(
            t.comments(),
            [
                "COMMENT ON TABLE \"app\".\"Order\" IS 'Customer''s orders'",
                "COMMENT ON COLUMN \"app\".\"Order\".\"label\" IS 'Shown on the invoice'",
            ]
        );
        assert_eq!(
            t.sequence_values(),
            [
                "SELECT pg_catalog.setval(pg_get_serial_sequence('\"app\".\"Order\"', 'id'), 42, true)",
                "SELECT pg_catalog.setval('\"app\".\"Order_n_seq\"', 7, true)",
            ]
        );
    }

    #[test]
    fn pg_full_ddl_script() {
        let ddl = order_table().ddl();
        assert!(ddl.starts_with("CREATE SEQUENCE IF NOT EXISTS \"app\".\"Order_n_seq\" AS integer;\n\nCREATE TABLE"));
        assert!(ddl.contains(";\n\nCREATE INDEX order_label ON app.\"Order\" USING btree (label);\n"));
        assert!(ddl.ends_with("IS 'Shown on the invoice';\n"));
    }

    #[test]
    fn pg_hostile_names_stay_quoted() {
        let t = PgRelation::from_rows(
            "s\"; DROP SCHEMA x; --",
            "t'\"",
            &row(&[Some("r"), Some("p"), Some("it's\n-- fine"), None]),
            vec![row(&[Some("c\"x"), Some("text"), Some("NO"), None, Some(""), Some(""), None, None, None])],
            vec![],
            vec![],
            vec![],
            vec![row(&[
                Some("c\"x"),
                Some("s'q"),
                Some("q\"s"),
                Some("default"),
                Some("1; DROP TABLE x"),
                Some("bigint; DROP TABLE x"),
                Some("1"),
                Some("1"),
                Some("1"),
                Some("2"),
                Some("1"),
                Some("NO"),
            ])],
            vec![],
        );
        assert_eq!(
            t.create(true),
            [
                "CREATE SEQUENCE IF NOT EXISTS \"s'q\".\"q\"\"s\"",
                "CREATE TABLE \"s\"\"; DROP SCHEMA x; --\".\"t'\"\"\" (\n    \"c\"\"x\" text\n)",
            ]
        );
        assert_eq!(t.comments(), ["COMMENT ON TABLE \"s\"\"; DROP SCHEMA x; --\".\"t'\"\"\" IS 'it''s\n-- fine'"]);
        assert!(t.sequence_values().is_empty(), "a value that isn't a number is dropped");
    }

    #[test]
    fn pg_views_and_empty_tables() {
        let view = PgRelation::from_rows(
            "public",
            "v",
            &row(&[Some("v"), Some("p"), None, Some(" SELECT 1 AS one;")]),
            vec![],
            vec![],
            vec![],
            vec![],
            vec![],
            vec![],
        );
        assert_eq!(view.ddl(), "CREATE VIEW \"public\".\"v\" AS\nSELECT 1 AS one;\n");
        let mat = PgRelation { kind: "m".into(), ..view };
        assert_eq!(mat.ddl(), "CREATE MATERIALIZED VIEW \"public\".\"v\" AS\nSELECT 1 AS one;\n");
        let unpopulated = PgRelation { populated: false, ..mat };
        assert!(unpopulated.ddl().ends_with("SELECT 1 AS one\nWITH NO DATA;\n"));

        let empty = PgRelation {
            schema: "public".into(),
            name: "e".into(),
            kind: "r".into(),
            unlogged: true,
            ..Default::default()
        };
        assert_eq!(empty.ddl(), "CREATE UNLOGGED TABLE \"public\".\"e\" ();\n");
    }

    #[test]
    fn pg_identity_by_default_and_virtual_columns() {
        let col = |identity: &str, generated: &str, default: Option<&str>| {
            PgRelation::column_sql(
                &PgColumn {
                    name: "c".into(),
                    data_type: "integer".into(),
                    identity: identity.into(),
                    generated: generated.into(),
                    default: default.map(Into::into),
                    ..Default::default()
                },
                None,
            )
        };
        assert_eq!(col("d", "", None), "\"c\" integer GENERATED BY DEFAULT AS IDENTITY");
        assert_eq!(col("", "v", Some("(a + 1)")), "\"c\" integer GENERATED ALWAYS AS ((a + 1)) VIRTUAL");
        assert_eq!(col("", "", Some("0")), "\"c\" integer DEFAULT 0");
        assert_eq!(col("", "", None), "\"c\" integer");
    }

    #[test]
    fn pg_partitions_and_inheritance() {
        let col = |name: &str, inherited: bool| PgColumn {
            name: name.into(),
            data_type: "integer".into(),
            inherited,
            ..Default::default()
        };
        let parents = |p: &[(&str, &str)]| p.iter().map(|(s, n)| row(&[Some(s), Some(n)])).collect::<Vec<_>>();
        let rel = |kind: &str, bound: Option<&str>, key: Option<&str>, p: &[(&str, &str)]| {
            PgRelation::from_rows(
                "app",
                "t",
                &row(&[Some(kind), Some("p"), None, None, key, bound, Some("YES")]),
                vec![],
                vec![],
                vec![row(&[Some("CREATE INDEX t_x ON ONLY app.t USING btree (x)")])],
                vec![],
                vec![],
                parents(p),
            )
        };

        let parent = rel("p", None, Some("RANGE (x)"), &[]);
        let parent = PgRelation { columns: vec![col("x", false)], ..parent };
        assert_eq!(parent.create(true), ["CREATE TABLE \"app\".\"t\" (\n    \"x\" integer\n)\nPARTITION BY RANGE (x)"]);
        assert_eq!(parent.indexes, ["CREATE INDEX t_x ON app.t USING btree (x)"], "creates the partitions' too");

        let part = rel("r", Some("FOR VALUES FROM (1) TO (10)"), None, &[("app", "p\"x")]);
        let part = PgRelation {
            columns: vec![col("x", false)],
            constraints: vec![PgConstraint {
                name: "c".into(),
                kind: "c".into(),
                definition: "CHECK ((x > 2))".into(),
            }],
            ..part
        };
        assert_eq!(
            part.create(false),
            ["CREATE TABLE \"app\".\"t\" PARTITION OF \"app\".\"p\"\"x\" (\n    CONSTRAINT \"c\" CHECK ((x > 2))\n)\n\
              FOR VALUES FROM (1) TO (10)"]
        );
        assert_eq!(part.indexes, ["CREATE INDEX t_x ON ONLY app.t USING btree (x)"], "only partitioned tables");
        let sub = rel("p", Some("DEFAULT"), Some("LIST (y)"), &[("app", "p")]);
        assert_eq!(
            sub.create(false),
            ["CREATE TABLE \"app\".\"t\" PARTITION OF \"app\".\"p\"\nDEFAULT\nPARTITION BY LIST (y)"]
        );

        let child = rel("r", None, None, &[("app", "a"), ("b", "c")]);
        let child = PgRelation { columns: vec![col("x", true), col("y", false)], ..child };
        assert_eq!(
            child.create(false),
            ["CREATE TABLE \"app\".\"t\" (\n    \"y\" integer\n)\nINHERITS (\"app\".\"a\", \"b\".\"c\")"]
        );
        let bare = PgRelation { columns: vec![col("x", true)], ..child };
        assert_eq!(bare.create(false), ["CREATE TABLE \"app\".\"t\" ()\nINHERITS (\"app\".\"a\", \"b\".\"c\")"]);
    }

    #[test]
    fn pg_partitioned_index_definitions() {
        assert_eq!(
            cascade_index("CREATE UNIQUE INDEX i ON ONLY s.t USING btree (a)"),
            "CREATE UNIQUE INDEX i ON s.t USING btree (a)"
        );
        // ` ON ONLY ` inside a quoted name stays.
        assert_eq!(
            cascade_index("CREATE INDEX \"x ON ONLY \"\"y\" ON ONLY s.t USING btree (a)"),
            "CREATE INDEX \"x ON ONLY \"\"y\" ON s.t USING btree (a)"
        );
        let plain = "CREATE INDEX \"a ON ONLY b\" ON s.t USING btree (a)";
        assert_eq!(cascade_index(plain), plain);
        assert_eq!(cascade_index("CREATE INDEX \"broken"), "CREATE INDEX \"broken");
    }

    #[test]
    fn pg_sequence_options() {
        let o = |t: &str, start, inc, min, max, cache, cycle| PgSeqOptions {
            data_type: t.into(),
            start,
            increment: inc,
            min,
            max,
            cache,
            cycle,
        };
        assert_eq!(o("bigint", 1, 1, 1, i64::MAX, 1, false).sql(true), "");
        assert_eq!(o("integer", 1, 1, 1, i32::MAX as i64, 1, false).sql(true), "AS integer");
        assert_eq!(o("integer", 1, 1, 1, i32::MAX as i64, 1, false).sql(false), "");
        assert_eq!(
            o("bigint", 1000, 10, 1, 99999, 20, true).sql(true),
            "START WITH 1000 INCREMENT BY 10 MAXVALUE 99999 CACHE 20 CYCLE"
        );
        // Descending: starts at the max, from -1 down to the type's minimum by default.
        assert_eq!(o("smallint", -1, -1, i16::MIN as i64, -1, 1, false).sql(true), "AS smallint INCREMENT BY -1");
        assert_eq!(o("bigint", 0, -2, -100, 0, 1, false).sql(true), "INCREMENT BY -2 MINVALUE -100 MAXVALUE 0");
        let row = row(&[Some("x"), Some("integer; DROP"), Some("1"), Some("1"), Some("1"), Some("2"), Some("1")]);
        assert_eq!(PgSeqOptions::from_cells(&row, 1), None, "only the three sequence types");
    }

    #[test]
    fn scripts_end_each_statement_once() {
        assert_eq!(script(&["CREATE TABLE a (x int)".into(), "CREATE INDEX i ON a (x);  ".into()]), {
            "CREATE TABLE a (x int);\n\nCREATE INDEX i ON a (x);\n"
        });
    }

    #[tokio::test]
    async fn sqlite_ddl_has_table_indexes_and_triggers() {
        let dir = std::env::temp_dir().join(format!("rustgrip-ddl-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let s = Session::open(&super::super::tests::sqlite_cfg(&dir.join("d.db")), None, None).await.unwrap();
        let r = s
            .execute(
                "CREATE TABLE item (id INTEGER PRIMARY KEY, name TEXT UNIQUE, price REAL);
                 CREATE INDEX item_price ON item (price);
                 CREATE TRIGGER item_touch AFTER UPDATE ON item BEGIN SELECT 1; END;
                 CREATE TABLE other (id INTEGER);
                 CREATE VIEW cheap AS SELECT * FROM item WHERE price < 1;"
                    .into(),
                None,
            )
            .await;
        assert_eq!(r.error, None);

        let ddl = s.table_ddl("main", "item").await.unwrap();
        assert_eq!(
            ddl,
            "CREATE TABLE item (id INTEGER PRIMARY KEY, name TEXT UNIQUE, price REAL);\n\n\
             CREATE INDEX item_price ON item (price);\n\n\
             CREATE TRIGGER item_touch AFTER UPDATE ON item BEGIN SELECT 1; END;\n",
            "no autoindex (no sql), nothing from the other table"
        );
        assert_eq!(
            s.table_ddl("main", "cheap").await.unwrap(),
            "CREATE VIEW cheap AS SELECT * FROM item WHERE price < 1;\n"
        );
        // A quote in the name is just data: bound, not spliced into the query.
        assert_eq!(s.table_ddl("main", "x' OR '1'='1").await.unwrap_err().to_string(), "No such table or view");
        assert!(s.table_ddl("nope\"", "item").await.is_err(), "unknown schema");

        s.close().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
