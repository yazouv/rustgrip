//! Postgres schema dumps: what a schema holds besides its tables (extensions it uses, types,
//! functions, views, triggers), the order to create and drop it all, and the dump body.
//! Child module of `transfer`, so it streams the rows with the same formatter.
//!
//! Names only go into catalog queries as bound parameters. Identifiers written back are quoted
//! with `quote_ansi`, text with `lit`; what the server renders (`pg_get_functiondef`,
//! `format_type`, `pg_get_constraintdef`, `pg_get_expr`) is already valid SQL. Names in `-- `
//! lines go through `comment` (see `section`).

use std::collections::{HashMap, HashSet};

use super::super::ddl::{PgColumn, PgRelation, PgSeqOptions, PgSeqUse, PgSequence, lit};
use super::*;

/// Header of a Postgres dump, after the name, server version and date.
pub(super) const HEADER: &str = "\
-- Structure rebuilt from the catalogs, in this order: what the restore replaces is dropped, then the
-- extensions the schema uses, sequences, types (enums, composites, domains, ranges) and functions /
-- procedures in dependency order, the tables (partitioned tables with their partitions, inheritance)
-- each followed by its data, then foreign keys, indexes, views and materialized views in dependency
-- order, triggers, comments, owners and grants, then row-level security (enabled after the data,
-- so it doesn't filter the restore's rows). Triggers are created after the data, so restoring
-- doesn't fire them. Function bodies aren't checked on restore (check_function_bodies is off): a
-- mistake in one only shows when it's called.
-- Owners, grants and policies name roles: each such statement only runs where the role exists (an
-- owner also needs the restoring user to be a member of it), so the dump restores on a server
-- without them and skips what it can't give. A policy keeps the roles that exist, and is skipped
-- when none do (it would apply to nobody). Grants are made by the owner, whoever granted them.
-- Default privileges set for the schema (ALTER DEFAULT PRIVILEGES ... IN SCHEMA) are added to the
-- ones already there. Publications whose tables are all in the schema (Postgres 15+) are created,
-- or set to the dumped tables and options if one of that name exists; a restoring user without
-- the right to (CREATE on the database, superuser for TABLES IN SCHEMA) gets a warning instead.
-- Not included: database-wide default privileges, publications FOR ALL TABLES or naming other
-- schemas, rules, aggregates, operators, base types written in C, foreign tables, statistics
-- objects, storage parameters.
-- Dropped first: the schema's views, tables, sequences, functions and types that the dump creates
-- (extensions are kept). An object outside the dump that depends on them makes the restore fail.
";

/// Identity, serial and default sequences come with their tables; these are the others.
const PG_FREE_SEQUENCES: &str = "SELECT s.relname::text, CASE WHEN has_sequence_privilege(s.oid, 'SELECT,USAGE') THEN pg_sequence_last_value(s.oid)::text END, \
       format_type(q.seqtypid, NULL), q.seqstart::text, q.seqincrement::text, \
       q.seqmin::text, q.seqmax::text, q.seqcache::text, CASE WHEN q.seqcycle THEN 'YES' ELSE 'NO' END \
     FROM pg_class s JOIN pg_namespace n ON n.oid = s.relnamespace \
     JOIN pg_sequence q ON q.seqrelid = s.oid \
     WHERE n.nspname = $1 AND s.relkind = 'S' AND NOT EXISTS (SELECT 1 FROM pg_depend d \
       WHERE d.classid = 'pg_class'::regclass AND d.objid = s.oid AND d.deptype IN ('i', 'e')) \
     ORDER BY 1";

// Objects created by an extension (`pg_depend` deptype 'e') come back with the extension.
const PG_RELATIONS: &str = "SELECT c.oid::text, c.relname::text \
     FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
     WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v', 'm') AND NOT EXISTS (SELECT 1 FROM pg_depend e \
       WHERE e.classid = 'pg_class'::regclass AND e.objid = c.oid AND e.deptype = 'e') \
     ORDER BY c.relname";

// Enums, domains, ranges, and composite types made with CREATE TYPE (not the row types of tables).
const PG_TYPES: &str = "SELECT t.oid::text, t.typname::text, t.typtype::text, obj_description(t.oid, 'pg_type'), \
       CASE WHEN t.typtype = 'd' THEN format_type(t.typbasetype, t.typtypmod) END, \
       pg_get_expr(t.typdefaultbin, 'pg_type'::regclass), CASE WHEN t.typnotnull THEN 'YES' ELSE 'NO' END, \
       cn.nspname::text, co.collname::text \
     FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
     LEFT JOIN pg_type bt ON bt.oid = t.typbasetype \
     LEFT JOIN pg_collation co ON co.oid = t.typcollation AND t.typtype = 'd' AND t.typcollation <> bt.typcollation \
     LEFT JOIN pg_namespace cn ON cn.oid = co.collnamespace \
     WHERE n.nspname = $1 AND (t.typtype IN ('e', 'd', 'r') OR (t.typtype = 'c' AND EXISTS \
         (SELECT 1 FROM pg_class c WHERE c.oid = t.typrelid AND c.relkind = 'c'))) \
       AND NOT EXISTS (SELECT 1 FROM pg_depend e \
         WHERE e.classid = 'pg_type'::regclass AND e.objid = t.oid AND e.deptype = 'e') \
     ORDER BY t.typname";

const PG_ENUM_LABELS: &str = "SELECT e.enumtypid::text, e.enumlabel::text \
     FROM pg_enum e JOIN pg_type t ON t.oid = e.enumtypid JOIN pg_namespace n ON n.oid = t.typnamespace \
     WHERE n.nspname = $1 ORDER BY e.enumtypid, e.enumsortorder";

const PG_TYPE_ATTRIBUTES: &str = "SELECT t.oid::text, a.attname::text, format_type(a.atttypid, a.atttypmod), \
       cn.nspname::text, co.collname::text \
     FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
     JOIN pg_attribute a ON a.attrelid = t.typrelid JOIN pg_type at ON at.oid = a.atttypid \
     LEFT JOIN pg_collation co ON co.oid = a.attcollation AND a.attcollation <> at.typcollation \
     LEFT JOIN pg_namespace cn ON cn.oid = co.collnamespace \
     WHERE n.nspname = $1 AND t.typtype = 'c' AND a.attnum > 0 AND NOT a.attisdropped \
     ORDER BY t.oid, a.attnum";

const PG_DOMAIN_CHECKS: &str = "SELECT co.contypid::text, co.conname::text, pg_get_constraintdef(co.oid), \
       CASE WHEN co.convalidated THEN 'YES' ELSE 'NO' END \
     FROM pg_constraint co JOIN pg_type t ON t.oid = co.contypid JOIN pg_namespace n ON n.oid = t.typnamespace \
     WHERE n.nspname = $1 AND co.contype = 'c' ORDER BY co.contypid, co.conname";

// The multirange type exists from Postgres 14: read through to_jsonb so older servers work too.
const PG_RANGES: &str = "SELECT r.rngtypid::text, format_type(r.rngsubtype, NULL), \
       ocn.nspname::text, oc.opcname::text, cn.nspname::text, co.collname::text, \
       pn.nspname::text, p.proname::text, mn.nspname::text, mt.typname::text \
     FROM pg_range r JOIN pg_type t ON t.oid = r.rngtypid JOIN pg_namespace n ON n.oid = t.typnamespace \
     JOIN pg_type st ON st.oid = r.rngsubtype \
     LEFT JOIN pg_opclass oc ON oc.oid = r.rngsubopc AND NOT oc.opcdefault \
     LEFT JOIN pg_namespace ocn ON ocn.oid = oc.opcnamespace \
     LEFT JOIN pg_collation co ON co.oid = r.rngcollation AND r.rngcollation <> st.typcollation \
     LEFT JOIN pg_namespace cn ON cn.oid = co.collnamespace \
     LEFT JOIN pg_proc p ON p.oid = r.rngsubdiff LEFT JOIN pg_namespace pn ON pn.oid = p.pronamespace \
     LEFT JOIN pg_type mt ON mt.oid = (to_jsonb(r) ->> 'rngmultitypid')::oid \
     LEFT JOIN pg_namespace mn ON mn.oid = mt.typnamespace \
     WHERE n.nspname = $1";

// Functions, procedures and window functions (aggregates have no pg_get_functiondef); not the
// constructors a range type makes for itself (deptype 'i') nor extension members ('e').
const PG_FUNCTIONS: &str = "SELECT p.oid::text, p.proname::text, p.prokind::text, \
       pg_get_function_identity_arguments(p.oid), pg_get_functiondef(p.oid), obj_description(p.oid, 'pg_proc') \
     FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
     WHERE n.nspname = $1 AND p.prokind IN ('f', 'p', 'w') AND NOT EXISTS (SELECT 1 FROM pg_depend e \
       WHERE e.classid = 'pg_proc'::regclass AND e.objid = p.oid AND e.deptype IN ('e', 'i')) \
     ORDER BY p.proname, 4";

// Extensions owning something the schema's objects use (a column type, a function in a
// default, an operator class in an index...), or living in the schema. The element type stands
// for an array type. plpgsql is in every database.
const PG_EXTENSIONS: &str = "WITH ns AS (SELECT oid FROM pg_namespace WHERE nspname = $1), \
     objs(classid, objid) AS ( \
       SELECT 'pg_class'::regclass::oid, c.oid FROM pg_class c JOIN ns ON ns.oid = c.relnamespace \
       UNION ALL SELECT 'pg_type'::regclass::oid, t.oid FROM pg_type t JOIN ns ON ns.oid = t.typnamespace \
       UNION ALL SELECT 'pg_proc'::regclass::oid, p.oid FROM pg_proc p JOIN ns ON ns.oid = p.pronamespace \
       UNION ALL SELECT 'pg_constraint'::regclass::oid, co.oid FROM pg_constraint co \
         JOIN ns ON ns.oid = co.connamespace \
       UNION ALL SELECT 'pg_attrdef'::regclass::oid, ad.oid FROM pg_attrdef ad \
         JOIN pg_class c ON c.oid = ad.adrelid JOIN ns ON ns.oid = c.relnamespace \
       UNION ALL SELECT 'pg_rewrite'::regclass::oid, rw.oid FROM pg_rewrite rw \
         JOIN pg_class c ON c.oid = rw.ev_class JOIN ns ON ns.oid = c.relnamespace \
       UNION ALL SELECT 'pg_trigger'::regclass::oid, tg.oid FROM pg_trigger tg \
         JOIN pg_class c ON c.oid = tg.tgrelid JOIN ns ON ns.oid = c.relnamespace), \
     refs(classid, objid) AS ( \
       SELECT d.refclassid, d.refobjid FROM pg_depend d \
         JOIN objs o ON o.classid = d.classid AND o.objid = d.objid \
       UNION SELECT 'pg_type'::regclass::oid, t.typelem FROM pg_depend d \
         JOIN objs o ON o.classid = d.classid AND o.objid = d.objid \
         JOIN pg_type t ON d.refclassid = 'pg_type'::regclass AND t.oid = d.refobjid AND t.typelem <> 0) \
     SELECT e.extname::text, en.nspname::text FROM refs r \
       JOIN pg_depend m ON m.classid = r.classid AND m.objid = r.objid \
         AND m.refclassid = 'pg_extension'::regclass AND m.deptype = 'e' \
       JOIN pg_extension e ON e.oid = m.refobjid JOIN pg_namespace en ON en.oid = e.extnamespace \
       WHERE e.extname <> 'plpgsql' \
     UNION SELECT e.extname::text, en.nspname::text FROM pg_extension e \
       JOIN ns ON ns.oid = e.extnamespace JOIN pg_namespace en ON en.oid = e.extnamespace \
       WHERE e.extname <> 'plpgsql' \
     ORDER BY 1";

// Dependencies between the schema's objects, each one named by what the dump creates:
// t (type, an array type stands for its element), f (function), r (table or view; a table's row
// type, a default, a constraint or a view's rule stands for its table / view).
const PG_DEPENDENCIES: &str = "WITH ns AS (SELECT oid FROM pg_namespace WHERE nspname = $1), \
     node(classid, objid, kind, node) AS ( \
       SELECT 'pg_type'::regclass::oid, t.oid, \
           CASE WHEN c.relkind IN ('r', 'p', 'v', 'm') THEN 'r' ELSE 't' END, \
           CASE WHEN c.relkind IN ('r', 'p', 'v', 'm') THEN c.oid ELSE t.oid END \
         FROM pg_type t JOIN ns ON ns.oid = t.typnamespace LEFT JOIN pg_class c ON c.oid = t.typrelid \
         WHERE NOT EXISTS (SELECT 1 FROM pg_type el WHERE el.typarray = t.oid) \
       UNION ALL SELECT 'pg_type'::regclass::oid, t.oid, \
           CASE WHEN c.relkind IN ('r', 'p', 'v', 'm') THEN 'r' ELSE 't' END, \
           CASE WHEN c.relkind IN ('r', 'p', 'v', 'm') THEN c.oid ELSE el.oid END \
         FROM pg_type t JOIN ns ON ns.oid = t.typnamespace JOIN pg_type el ON el.typarray = t.oid \
         LEFT JOIN pg_class c ON c.oid = el.typrelid \
       UNION ALL SELECT 'pg_class'::regclass::oid, c.oid, CASE WHEN c.relkind = 'c' THEN 't' ELSE 'r' END, \
           CASE WHEN c.relkind = 'c' THEN c.reltype ELSE c.oid END \
         FROM pg_class c JOIN ns ON ns.oid = c.relnamespace \
       UNION ALL SELECT 'pg_proc'::regclass::oid, p.oid, 'f', p.oid FROM pg_proc p JOIN ns ON ns.oid = p.pronamespace \
       UNION ALL SELECT 'pg_constraint'::regclass::oid, co.oid, CASE WHEN co.contypid <> 0 THEN 't' ELSE 'r' END, \
           CASE WHEN co.contypid <> 0 THEN co.contypid ELSE co.conrelid END \
         FROM pg_constraint co JOIN ns ON ns.oid = co.connamespace \
       UNION ALL SELECT 'pg_attrdef'::regclass::oid, ad.oid, 'r', ad.adrelid FROM pg_attrdef ad \
         JOIN pg_class c ON c.oid = ad.adrelid JOIN ns ON ns.oid = c.relnamespace \
       UNION ALL SELECT 'pg_rewrite'::regclass::oid, rw.oid, 'r', rw.ev_class FROM pg_rewrite rw \
         JOIN pg_class c ON c.oid = rw.ev_class JOIN ns ON ns.oid = c.relnamespace) \
     SELECT DISTINCT s.kind, s.node::text, r.kind, r.node::text FROM pg_depend d \
       JOIN node s ON s.classid = d.classid AND s.objid = d.objid \
       JOIN node r ON r.classid = d.refclassid AND r.objid = d.refobjid \
     WHERE d.deptype IN ('n', 'a', 'i') AND (s.kind <> r.kind OR s.node <> r.node)";

// Owner and ACL state of the schema and its relations, sequences, functions and types (`PgSchema`
// keeps those the dump creates). kind: n (schema), r (table / view), s (sequence), f, T (type).
// `owned`: a serial / identity sequence, whose owner follows its table's.
const PG_ACCESS: &str = "WITH ns AS (SELECT n.oid, n.nspname, n.nspowner, n.nspacl FROM pg_namespace n \
       WHERE n.nspname = $1) \
     SELECT 'n', ns.oid::text, ns.nspname::text, pg_get_userbyid(ns.nspowner)::text, \
       CASE WHEN ns.nspacl IS NULL THEN 'NO' ELSE 'YES' END, 'NO', 'NO', 'NO' FROM ns \
     UNION ALL SELECT CASE WHEN c.relkind = 'S' THEN 's' ELSE 'r' END, c.oid::text, c.relname::text, \
       pg_get_userbyid(c.relowner)::text, CASE WHEN c.relacl IS NULL THEN 'NO' ELSE 'YES' END, \
       CASE WHEN EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid \
         AND d.refclassid = 'pg_class'::regclass AND d.deptype IN ('a', 'i')) THEN 'YES' ELSE 'NO' END, \
       CASE WHEN c.relrowsecurity THEN 'YES' ELSE 'NO' END, CASE WHEN c.relforcerowsecurity THEN 'YES' ELSE 'NO' END \
       FROM pg_class c JOIN ns ON ns.oid = c.relnamespace WHERE c.relkind IN ('r', 'p', 'v', 'm', 'S') \
     UNION ALL SELECT 'f', p.oid::text, p.proname::text, pg_get_userbyid(p.proowner)::text, \
       CASE WHEN p.proacl IS NULL THEN 'NO' ELSE 'YES' END, 'NO', 'NO', 'NO' \
       FROM pg_proc p JOIN ns ON ns.oid = p.pronamespace WHERE p.prokind IN ('f', 'p', 'w') \
     UNION ALL SELECT 'T', t.oid::text, t.typname::text, pg_get_userbyid(t.typowner)::text, \
       CASE WHEN t.typacl IS NULL THEN 'NO' ELSE 'YES' END, 'NO', 'NO', 'NO' \
       FROM pg_type t JOIN ns ON ns.oid = t.typnamespace WHERE t.typtype IN ('e', 'c', 'd', 'r') \
     ORDER BY 1, 3, 2";

// The grants of the ACLs above (and of the columns, kind r with a column name), in ACL order:
// one row per ACL item and grant option, its privileges joined with ','. `all`: every privilege
// the object kind has (written ALL, so a dump from a newer server restores on an older one).
// The grantor isn't kept: a restore's GRANT is recorded as made by the owner.
const PG_GRANTS: &str = "WITH ns AS (SELECT n.oid, n.nspacl FROM pg_namespace n WHERE n.nspname = $1), \
     acl(kind, oid, attnum, col, acl, deftype) AS ( \
       SELECT 'n', ns.oid, 0::int2, NULL::text, ns.nspacl, 'n'::\"char\" FROM ns \
       UNION ALL SELECT CASE WHEN c.relkind = 'S' THEN 's' ELSE 'r' END, c.oid, 0::int2, NULL::text, c.relacl, \
         CASE WHEN c.relkind = 'S' THEN 's' ELSE 'r' END::\"char\" \
         FROM pg_class c JOIN ns ON ns.oid = c.relnamespace WHERE c.relkind IN ('r', 'p', 'v', 'm', 'S') \
       UNION ALL SELECT 'r', c.oid, a.attnum, a.attname::text, a.attacl, 'c'::\"char\" FROM pg_attribute a \
         JOIN pg_class c ON c.oid = a.attrelid JOIN ns ON ns.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p', 'v', 'm') AND a.attnum > 0 AND NOT a.attisdropped \
       UNION ALL SELECT 'f', p.oid, 0::int2, NULL::text, p.proacl, 'f'::\"char\" \
         FROM pg_proc p JOIN ns ON ns.oid = p.pronamespace \
       UNION ALL SELECT 'T', t.oid, 0::int2, NULL::text, t.typacl, 'T'::\"char\" \
         FROM pg_type t JOIN ns ON ns.oid = t.typnamespace) \
     SELECT a.kind, a.oid::text, a.col, \
       CASE WHEN x.grantee = 0 THEN NULL ELSE pg_get_userbyid(x.grantee)::text END, \
       CASE WHEN x.is_grantable THEN 'YES' ELSE 'NO' END, \
       string_agg(x.privilege_type, ',' ORDER BY x.privilege_type), \
       CASE WHEN count(*) = (SELECT count(*) FROM aclexplode(acldefault(a.deftype, 10::oid)) d \
         WHERE d.grantee = 10) THEN 'YES' ELSE 'NO' END \
     FROM acl a CROSS JOIN LATERAL unnest(a.acl) WITH ORDINALITY u(item, n) \
       CROSS JOIN LATERAL aclexplode(ARRAY[u.item]) x \
     WHERE a.acl IS NOT NULL \
     GROUP BY a.kind, a.oid, a.attnum, a.col, u.n, x.grantee, x.is_grantable, a.deftype \
     ORDER BY a.kind, a.oid, a.attnum, u.n, x.is_grantable";

// Row-level security policies; roles as a JSON array, empty for PUBLIC.
const PG_POLICIES: &str = "SELECT p.polrelid::text, p.polname::text, \
       CASE WHEN p.polpermissive THEN 'YES' ELSE 'NO' END, p.polcmd::text, \
       (SELECT json_agg(pg_get_userbyid(r.role) ORDER BY r.n) FROM unnest(p.polroles) WITH ORDINALITY r(role, n) \
         WHERE r.role <> 0)::text, \
       pg_get_expr(p.polqual, p.polrelid), pg_get_expr(p.polwithcheck, p.polrelid) \
     FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
     WHERE n.nspname = $1 ORDER BY c.relname, p.polname";

// Default privileges given in the schema, as the grants above (`all`: every privilege of the
// object type). The schema-scoped ones can only add privileges to the global defaults.
const PG_DEFAULT_PRIVILEGES: &str = "WITH ns AS (SELECT oid FROM pg_namespace WHERE nspname = $1) \
     SELECT pg_get_userbyid(d.defaclrole)::text, d.defaclobjtype::text, \
       CASE WHEN x.grantee = 0 THEN NULL ELSE pg_get_userbyid(x.grantee)::text END, \
       CASE WHEN x.is_grantable THEN 'YES' ELSE 'NO' END, \
       string_agg(x.privilege_type, ',' ORDER BY x.privilege_type), \
       CASE WHEN count(*) = (SELECT count(*) FROM aclexplode(acldefault( \
         CASE d.defaclobjtype WHEN 'S' THEN 's'::\"char\" ELSE d.defaclobjtype END, 10::oid)) a \
         WHERE a.grantee = 10) THEN 'YES' ELSE 'NO' END \
     FROM pg_default_acl d JOIN ns ON ns.oid = d.defaclnamespace \
       CROSS JOIN LATERAL unnest(d.defaclacl) WITH ORDINALITY u(item, n) \
       CROSS JOIN LATERAL aclexplode(ARRAY[u.item]) x \
     GROUP BY d.oid, d.defaclrole, d.defaclobjtype, u.n, x.grantee, x.is_grantable \
     ORDER BY 1, 2, d.oid, u.n, x.is_grantable";

// Publications (Postgres 15+) whose members are all in the schema: not FOR ALL TABLES, and no
// table or TABLES IN SCHEMA of another schema. Tables as a JSON array of [name, row filter,
// column list or null]; then whether the whole schema is published.
const PG_PUBLICATIONS: &str = "SELECT p.pubname::text, pg_get_userbyid(p.pubowner)::text, \
       concat_ws(', ', CASE WHEN p.pubinsert THEN 'insert' END, CASE WHEN p.pubupdate THEN 'update' END, \
         CASE WHEN p.pubdelete THEN 'delete' END, CASE WHEN p.pubtruncate THEN 'truncate' END), \
       CASE WHEN p.pubviaroot THEN 'YES' ELSE 'NO' END, \
       (SELECT json_agg(json_build_array(c.relname, pg_get_expr(pr.prqual, pr.prrelid), \
           (SELECT json_agg(a.attname ORDER BY k.i) FROM unnest(pr.prattrs::int2[]) WITH ORDINALITY k(n, i) \
             JOIN pg_attribute a ON a.attrelid = pr.prrelid AND a.attnum = k.n)) ORDER BY c.relname) \
         FROM pg_publication_rel pr JOIN pg_class c ON c.oid = pr.prrelid WHERE pr.prpubid = p.oid)::text, \
       CASE WHEN EXISTS (SELECT 1 FROM pg_publication_namespace pn WHERE pn.pnpubid = p.oid) THEN 'YES' ELSE 'NO' END \
     FROM pg_publication p \
     WHERE NOT p.puballtables \
       AND (EXISTS (SELECT 1 FROM pg_publication_rel pr WHERE pr.prpubid = p.oid) \
         OR EXISTS (SELECT 1 FROM pg_publication_namespace pn WHERE pn.pnpubid = p.oid)) \
       AND NOT EXISTS (SELECT 1 FROM pg_publication_rel pr JOIN pg_class c ON c.oid = pr.prrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace WHERE pr.prpubid = p.oid AND n.nspname <> $1) \
       AND NOT EXISTS (SELECT 1 FROM pg_publication_namespace pn JOIN pg_namespace n ON n.oid = pn.pnnspid \
         WHERE pn.pnpubid = p.oid AND n.nspname <> $1) \
     ORDER BY 1";

/// The privileges a GRANT may name: what `aclexplode` gives back is checked against this list.
const PRIVILEGES: [&str; 13] = [
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "TRUNCATE",
    "REFERENCES",
    "TRIGGER",
    "MAINTAIN",
    "EXECUTE",
    "USAGE",
    "CREATE",
    "TEMPORARY",
    "CONNECT",
];

type Rows = Vec<Vec<Option<String>>>;
type Parts = Vec<(&'static str, Vec<String>)>;

fn cell(r: &[Option<String>], i: usize) -> Option<String> {
    r.get(i).cloned().flatten()
}

fn qualify(schema: &str, name: &str) -> String {
    format!("{}.{}", quote_ansi(schema), quote_ansi(name))
}

fn qualify_pair(p: &(String, String)) -> String {
    qualify(&p.0, &p.1)
}

/// A field of a composite type.
#[derive(Debug, Clone, PartialEq)]
pub struct PgAttribute {
    pub name: String,
    /// `format_type()`.
    pub data_type: String,
    pub collation: Option<(String, String)>,
}

/// A domain's CHECK constraint: `definition` is `pg_get_constraintdef()`.
#[derive(Debug, Clone, PartialEq)]
pub struct PgCheck {
    pub name: String,
    pub definition: String,
    /// Not validated: added after the domain with `NOT VALID` (part of `definition`).
    pub validated: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PgRange {
    /// `format_type()` of the subtype.
    pub subtype: String,
    /// The subtype's operator class when it isn't the default one.
    pub opclass: Option<(String, String)>,
    pub collation: Option<(String, String)>,
    pub subdiff: Option<(String, String)>,
    pub multirange: Option<(String, String)>,
}

/// An enum, composite type, domain or range type.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PgType {
    pub oid: String,
    pub schema: String,
    pub name: String,
    /// `typtype`: e (enum), c (composite), d (domain), r (range).
    pub kind: String,
    pub comment: Option<String>,
    pub labels: Vec<String>,
    pub attributes: Vec<PgAttribute>,
    /// Domain: base type (`format_type()`), default (`pg_get_expr()`), NOT NULL, collation, checks.
    pub base: Option<String>,
    pub default: Option<String>,
    pub not_null: bool,
    pub collation: Option<(String, String)>,
    pub checks: Vec<PgCheck>,
    pub range: Option<PgRange>,
}

impl PgType {
    pub fn qualified(&self) -> String {
        qualify(&self.schema, &self.name)
    }

    fn what(&self) -> &'static str {
        if self.kind == "d" { "DOMAIN" } else { "TYPE" }
    }

    pub fn create(&self) -> Vec<String> {
        let q = self.qualified();
        match self.kind.as_str() {
            "e" => {
                let labels = self.labels.iter().map(|l| lit(l)).collect::<Vec<_>>().join(", ");
                vec![format!("CREATE TYPE {q} AS ENUM ({labels})")]
            }
            "c" => {
                let fields: Vec<String> = self
                    .attributes
                    .iter()
                    .map(|a| {
                        let collate = a.collation.as_ref().map(|c| format!(" COLLATE {}", qualify_pair(c)));
                        format!("{} {}{}", quote_ansi(&a.name), a.data_type, collate.unwrap_or_default())
                    })
                    .collect();
                let body =
                    if fields.is_empty() { "()".to_owned() } else { format!("(\n    {}\n)", fields.join(",\n    ")) };
                vec![format!("CREATE TYPE {q} AS {body}")]
            }
            "d" => {
                let mut s = format!("CREATE DOMAIN {q} AS {}", self.base.as_deref().unwrap_or("text"));
                if let Some(c) = &self.collation {
                    s += &format!(" COLLATE {}", qualify_pair(c));
                }
                if let Some(d) = &self.default {
                    s += &format!(" DEFAULT {d}");
                }
                if self.not_null {
                    s += " NOT NULL";
                }
                for c in self.checks.iter().filter(|c| c.validated) {
                    s += &format!("\n    CONSTRAINT {} {}", quote_ansi(&c.name), c.definition);
                }
                let mut out = vec![s];
                out.extend(
                    self.checks
                        .iter()
                        .filter(|c| !c.validated)
                        .map(|c| format!("ALTER DOMAIN {q} ADD CONSTRAINT {} {}", quote_ansi(&c.name), c.definition)),
                );
                out
            }
            "r" => {
                let Some(r) = &self.range else { return vec![] };
                let mut parts = vec![format!("SUBTYPE = {}", r.subtype)];
                let named = [
                    ("SUBTYPE_OPCLASS", &r.opclass),
                    ("COLLATION", &r.collation),
                    ("SUBTYPE_DIFF", &r.subdiff),
                    ("MULTIRANGE_TYPE_NAME", &r.multirange),
                ];
                parts
                    .extend(named.iter().filter_map(|(k, v)| v.as_ref().map(|v| format!("{k} = {}", qualify_pair(v)))));
                vec![format!("CREATE TYPE {q} AS RANGE ({})", parts.join(", "))]
            }
            _ => vec![],
        }
    }

    pub fn drop(&self) -> String {
        format!("DROP {} IF EXISTS {}", self.what(), self.qualified())
    }

    pub fn comment_sql(&self) -> Option<String> {
        self.comment.as_ref().map(|c| format!("COMMENT ON {} {} IS {}", self.what(), self.qualified(), lit(c)))
    }
}

/// A function or procedure, as `pg_get_functiondef` writes it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PgFunction {
    pub oid: String,
    pub schema: String,
    pub name: String,
    /// `prokind`: f (function), p (procedure), w (window function).
    pub kind: String,
    /// `pg_get_function_identity_arguments()`: the signature that names it in DROP / COMMENT.
    pub arguments: String,
    pub definition: String,
    pub comment: Option<String>,
}

impl PgFunction {
    fn what(&self) -> &'static str {
        if self.kind == "p" { "PROCEDURE" } else { "FUNCTION" }
    }

    fn signature(&self) -> String {
        format!("{}({})", qualify(&self.schema, &self.name), self.arguments)
    }

    pub fn drop(&self) -> String {
        format!("DROP {} IF EXISTS {}", self.what(), self.signature())
    }

    pub fn comment_sql(&self) -> Option<String> {
        self.comment.as_ref().map(|c| format!("COMMENT ON {} {} IS {}", self.what(), self.signature(), lit(c)))
    }
}

/// One GRANT: privileges of an ACL item (with the same grant option), on the object or a column.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PgGrant {
    pub column: Option<String>,
    /// None: PUBLIC.
    pub grantee: Option<String>,
    /// Empty: ALL.
    pub privileges: Vec<String>,
    pub grantable: bool,
}

/// Owner and privileges of something the dump creates, and the row security of a table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PgAccess {
    /// n (schema), r (table / view), s (sequence), f (function / procedure), T (type / domain).
    pub kind: String,
    pub oid: String,
    pub name: String,
    pub owner: String,
    /// A serial / identity sequence: its owner follows its table's (ALTER SEQUENCE OWNER refuses).
    pub owned: bool,
    /// The grants when the ACL isn't the default one (None).
    pub acl: Option<Vec<PgGrant>>,
    pub column_grants: Vec<PgGrant>,
    pub row_security: bool,
    pub force_row_security: bool,
}

/// A row-level security policy.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PgPolicy {
    pub name: String,
    pub permissive: bool,
    /// `polcmd`: r (SELECT), a (INSERT), w (UPDATE), d (DELETE), * (ALL).
    pub command: String,
    /// Empty: PUBLIC.
    pub roles: Vec<String>,
    /// `pg_get_expr()` of USING / WITH CHECK.
    pub using: Option<String>,
    pub check: Option<String>,
}

/// `sql` run only where `role` exists (`member`: and the restoring user is a member of it, which
/// OWNER TO needs), so a dump restores on a server without the dumped roles. The role and the
/// statement go into the DO block as string literals: no name can end it early.
fn if_role(role: &str, member: bool, sql: &str) -> String {
    if_roles(&[(role, member)], sql)
}

/// `if_role` for several roles: `sql` runs when all of them pass.
fn if_roles(roles: &[(&str, bool)], sql: &str) -> String {
    let checks = roles
        .iter()
        .map(|(role, member)| {
            let member = if *member { " AND pg_catalog.pg_has_role(oid, 'MEMBER')" } else { "" };
            format!("EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = {}{member})", lit(role))
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    let body = format!("BEGIN IF {checks} THEN EXECUTE {}; END IF; END", lit(sql));
    format!("DO {}", lit(&body))
}

impl PgGrant {
    /// `GRANT ... ON {on} TO ...`, behind a role check unless it's for PUBLIC; None when no
    /// privilege is left (an unknown name from the server isn't written).
    fn sql(&self, on: &str) -> Option<String> {
        let grant = self.clause(on)?;
        Some(match &self.grantee {
            None => grant,
            Some(r) => if_role(r, false, &grant),
        })
    }

    /// `GRANT ... ON {on} TO ...`, without the role check.
    fn clause(&self, on: &str) -> Option<String> {
        let privileges: Vec<&str> = if self.privileges.is_empty() {
            vec!["ALL"]
        } else {
            self.privileges.iter().map(String::as_str).filter(|p| PRIVILEGES.contains(p)).collect()
        };
        if privileges.is_empty() {
            return None;
        }
        let list = match &self.column {
            Some(c) => privileges.iter().map(|p| format!("{p} ({})", quote_ansi(c))).collect::<Vec<_>>().join(", "),
            None => privileges.join(", "),
        };
        let option = if self.grantable { " WITH GRANT OPTION" } else { "" };
        let to = self.grantee.as_deref().map_or("PUBLIC".to_owned(), quote_ansi);
        Some(format!("GRANT {list} ON {on} TO {to}{option}"))
    }
}

impl PgAccess {
    /// OWNER TO (`what` names the object for ALTER, e.g. `TABLE "s"."t"`).
    fn owner_sql(&self, what: &str) -> Option<String> {
        (!self.owned).then(|| if_role(&self.owner, true, &format!("ALTER {what} OWNER TO {}", quote_ansi(&self.owner))))
    }

    /// The ACL rebuilt on `on` (e.g. `TABLE "s"."t"`): what the defaults give PUBLIC and the
    /// owner is revoked, then each grant made again in order; then the column grants. The schema
    /// isn't dropped by the dump: what an earlier restore granted the roles is revoked too, so
    /// the grants come back in the same order.
    fn grants_sql(&self, on: &str) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(grants) = &self.acl {
            out.push(format!("REVOKE ALL ON {on} FROM PUBLIC"));
            out.push(if_role(&self.owner, false, &format!("REVOKE ALL ON {on} FROM {}", quote_ansi(&self.owner))));
            if self.kind == "n" {
                let mut seen = vec![&self.owner];
                for r in grants.iter().filter_map(|g| g.grantee.as_ref()) {
                    if !seen.contains(&r) {
                        seen.push(r);
                        out.push(if_role(r, false, &format!("REVOKE ALL ON {on} FROM {} CASCADE", quote_ansi(r))));
                    }
                }
            }
            out.extend(grants.iter().filter_map(|g| g.sql(on)));
        }
        out.extend(self.column_grants.iter().filter_map(|g| g.sql(on)));
        out
    }
}

impl PgPolicy {
    /// CREATE POLICY on `table`. For named roles it keeps those that exist on the server, and
    /// is skipped when none do: a policy for roles that aren't there applies to nobody.
    fn sql(&self, table: &str) -> String {
        let command = match self.command.as_str() {
            "r" => "SELECT",
            "a" => "INSERT",
            "w" => "UPDATE",
            "d" => "DELETE",
            _ => "ALL",
        };
        let kind = if self.permissive { "PERMISSIVE" } else { "RESTRICTIVE" };
        let head = format!("CREATE POLICY {} ON {table} AS {kind} FOR {command} TO ", quote_ansi(&self.name));
        let mut tail = String::new();
        if let Some(u) = &self.using {
            tail += &format!(" USING ({u})");
        }
        if let Some(c) = &self.check {
            tail += &format!(" WITH CHECK ({c})");
        }
        if self.roles.is_empty() {
            return format!("{head}PUBLIC{tail}");
        }
        let names = self.roles.iter().map(|r| lit(r)).collect::<Vec<_>>().join(", ");
        let body = format!(
            "DECLARE r text; BEGIN SELECT string_agg(pg_catalog.quote_ident(u.n), ', ' ORDER BY u.i) INTO r \
             FROM unnest(ARRAY[{names}]::text[]) WITH ORDINALITY u(n, i) \
             WHERE EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = u.n); \
             IF r IS NOT NULL THEN EXECUTE {} || r || {}; END IF; END",
            lit(&head),
            lit(&tail)
        );
        format!("DO {}", lit(&body))
    }
}

/// A default privilege given in the schema: what `role` creates there later gets `grant`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PgDefaultPrivilege {
    pub role: String,
    /// `defaclobjtype`: r (tables), S (sequences), f (functions), T (types).
    pub object_type: String,
    pub grant: PgGrant,
}

impl PgDefaultPrivilege {
    /// ALTER DEFAULT PRIVILEGES FOR ROLE ... IN SCHEMA ... GRANT, where the role exists and the
    /// restoring user is a member of it (ALTER DEFAULT PRIVILEGES FOR ROLE needs it), and the
    /// grantee exists.
    fn sql(&self, schema: &str) -> Option<String> {
        let objects = match self.object_type.as_str() {
            "r" => "TABLES",
            "S" => "SEQUENCES",
            "f" => "FUNCTIONS",
            "T" => "TYPES",
            _ => return None,
        };
        let grant = self.grant.clause(objects)?;
        let sql = format!(
            "ALTER DEFAULT PRIVILEGES FOR ROLE {} IN SCHEMA {} {grant}",
            quote_ansi(&self.role),
            quote_ansi(schema)
        );
        let mut roles = vec![(self.role.as_str(), true)];
        if let Some(g) = &self.grant.grantee {
            roles.push((g, false));
        }
        Some(if_roles(&roles, &sql))
    }
}

/// A publication of tables of the schema.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PgPublication {
    pub name: String,
    pub owner: String,
    /// `publish` option, e.g. `insert, update`.
    pub publish: String,
    pub via_root: bool,
    /// (table, row filter, column list).
    pub tables: Vec<(String, Option<String>, Option<Vec<String>>)>,
    /// FOR TABLES IN SCHEMA (the dumped one).
    pub whole_schema: bool,
}

impl PgPublication {
    /// Created where missing, else set to the dumped members and options; the owner given back
    /// where it exists and the restoring user is a member of it. A user without the right to
    /// gets a warning: the rest of the restore goes on.
    fn sql(&self, schema: &str) -> String {
        let name = quote_ansi(&self.name);
        let mut members: Vec<String> = Vec::new();
        if self.whole_schema {
            members.push(format!("TABLES IN SCHEMA {}", quote_ansi(schema)));
        }
        for (table, filter, columns) in &self.tables {
            let mut m = format!("TABLE ONLY {}", qualify(schema, table));
            if let Some(cols) = columns {
                m += &format!(" ({})", cols.iter().map(|c| quote_ansi(c)).collect::<Vec<_>>().join(", "));
            }
            if let Some(f) = filter {
                m += &format!(" WHERE ({f})");
            }
            members.push(m);
        }
        let members = members.join(", ");
        let options = format!("publish = {}, publish_via_partition_root = {}", lit(&self.publish), self.via_root);
        let owner = format!("ALTER PUBLICATION {name} OWNER TO {}", quote_ansi(&self.owner));
        let body = format!(
            "BEGIN \
               BEGIN \
                 IF EXISTS (SELECT 1 FROM pg_catalog.pg_publication WHERE pubname = {n}) THEN \
                   EXECUTE {set}; EXECUTE {opts}; \
                 ELSE EXECUTE {create}; END IF; \
               EXCEPTION WHEN insufficient_privilege OR feature_not_supported THEN \
                 RAISE WARNING 'Publication % not restored: %', {n}, SQLERRM; RETURN; \
               END; \
               IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = {o} AND pg_catalog.pg_has_role(oid, 'MEMBER')) THEN \
                 BEGIN EXECUTE {owner}; \
                 EXCEPTION WHEN insufficient_privilege THEN RAISE WARNING 'Publication % keeps its owner: %', {n}, SQLERRM; \
                 END; \
               END IF; \
             END",
            n = lit(&self.name),
            o = lit(&self.owner),
            set = lit(&format!("ALTER PUBLICATION {name} SET {members}")),
            opts = lit(&format!("ALTER PUBLICATION {name} SET ({options})")),
            create = lit(&format!("CREATE PUBLICATION {name} FOR {members} WITH ({options})")),
            owner = lit(&owner),
        );
        format!("DO {}", lit(&body))
    }
}

/// Something the dump creates and orders by dependencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Obj {
    Type(usize),
    Func(usize),
    /// A table or view, by index in `PgSchema::relations`.
    Rel(usize),
}

/// Catalog rows for `PgSchema::new`, from the queries above (all bound to the schema name).
#[derive(Debug, Default)]
pub struct PgSchemaRows {
    pub extensions: Rows,
    pub types: Rows,
    pub enum_labels: Rows,
    pub type_attributes: Rows,
    pub domain_checks: Rows,
    pub ranges: Rows,
    pub functions: Rows,
    pub sequences: Rows,
    pub dependencies: Rows,
    pub access: Rows,
    pub grants: Rows,
    pub policies: Rows,
    pub default_privileges: Rows,
    /// Empty before Postgres 15.
    pub publications: Rows,
}

/// What a dump of one Postgres schema creates.
#[derive(Debug, Default)]
pub struct PgSchema {
    pub name: String,
    /// (extension, its schema).
    pub extensions: Vec<(String, String)>,
    pub types: Vec<PgType>,
    pub functions: Vec<PgFunction>,
    /// Tables and views, with their oid.
    pub relations: Vec<(String, PgRelation)>,
    /// The schema's sequences that no table default uses (those come with their tables).
    pub sequences: Vec<PgSequence>,
    /// (dependent, referenced), each as (kind, oid): see `PG_DEPENDENCIES`.
    pub dependencies: Vec<((String, String), (String, String))>,
    /// Owners, grants and row security of the schema and of what the dump creates.
    pub access: Vec<PgAccess>,
    /// (table oid, policy).
    pub policies: Vec<(String, PgPolicy)>,
    pub default_privileges: Vec<PgDefaultPrivilege>,
    pub publications: Vec<PgPublication>,
}

/// The order to create things in, and so to drop them in reverse.
struct Plan {
    /// Types and functions needed by the tables.
    early: Vec<Obj>,
    /// Tables, parents before partitions / children.
    tables: Vec<usize>,
    /// Views, and types / functions that need a table or view.
    late: Vec<Obj>,
}

/// Kahn's algorithm keeping the given order among independent items: `needs[i]` lists what `i`
/// needs first. What a cycle leaves comes last, in the given order.
fn topo(needs: &[Vec<usize>]) -> Vec<usize> {
    let n = needs.len();
    let mut done = vec![false; n];
    let mut out = Vec::with_capacity(n);
    while let Some(i) = (0..n).find(|&i| !done[i] && needs[i].iter().all(|&d| done[d] || d == i)) {
        done[i] = true;
        out.push(i);
    }
    out.extend((0..n).filter(|&i| !done[i]));
    out
}

impl PgSchema {
    pub fn new(name: &str, relations: Vec<(String, PgRelation)>, rows: PgSchemaRows) -> Self {
        let pair = |r: &Vec<Option<String>>, i: usize| cell(r, i).zip(cell(r, i + 1));
        let mut types: Vec<PgType> = rows
            .types
            .iter()
            .map(|r| PgType {
                oid: cell(r, 0).unwrap_or_default(),
                schema: name.to_owned(),
                name: cell(r, 1).unwrap_or_default(),
                kind: cell(r, 2).unwrap_or_default(),
                comment: cell(r, 3),
                base: cell(r, 4),
                default: cell(r, 5),
                not_null: cell(r, 6).as_deref() == Some("YES"),
                collation: pair(r, 7),
                ..Default::default()
            })
            .collect();
        fn by_oid(types: &mut [PgType], oid: Option<String>) -> Option<&mut PgType> {
            let oid = oid?;
            types.iter_mut().find(|t| t.oid == oid)
        }
        for r in &rows.enum_labels {
            if let (Some(t), Some(label)) = (by_oid(&mut types, cell(r, 0)), cell(r, 1)) {
                t.labels.push(label);
            }
        }
        for r in &rows.type_attributes {
            if let Some(t) = by_oid(&mut types, cell(r, 0)) {
                t.attributes.push(PgAttribute {
                    name: cell(r, 1).unwrap_or_default(),
                    data_type: cell(r, 2).unwrap_or_default(),
                    collation: pair(r, 3),
                });
            }
        }
        for r in &rows.domain_checks {
            if let Some(t) = by_oid(&mut types, cell(r, 0)) {
                t.checks.push(PgCheck {
                    name: cell(r, 1).unwrap_or_default(),
                    definition: cell(r, 2).unwrap_or_default(),
                    validated: cell(r, 3).as_deref() != Some("NO"),
                });
            }
        }
        for r in &rows.ranges {
            if let Some(t) = by_oid(&mut types, cell(r, 0)) {
                t.range = Some(PgRange {
                    subtype: cell(r, 1).unwrap_or_default(),
                    opclass: pair(r, 2),
                    collation: pair(r, 4),
                    subdiff: pair(r, 6),
                    multirange: pair(r, 8),
                });
            }
        }
        let used: HashSet<(String, String)> = relations.iter().flat_map(|(_, r)| r.default_sequence_names()).collect();
        let yes = |r: &Vec<Option<String>>, i: usize| cell(r, i).as_deref() == Some("YES");
        let mut access: Vec<PgAccess> = rows
            .access
            .iter()
            .filter_map(|r| {
                Some(PgAccess {
                    kind: cell(r, 0)?,
                    oid: cell(r, 1)?,
                    name: cell(r, 2)?,
                    owner: cell(r, 3)?,
                    acl: yes(r, 4).then(Vec::new),
                    owned: yes(r, 5),
                    row_security: yes(r, 6),
                    force_row_security: yes(r, 7),
                    column_grants: vec![],
                })
            })
            .collect();
        for r in &rows.grants {
            let (Some(kind), Some(oid)) = (cell(r, 0), cell(r, 1)) else { continue };
            let Some(a) = access.iter_mut().find(|a| a.kind == kind && a.oid == oid) else { continue };
            let all = yes(r, 6);
            let grant = PgGrant {
                column: cell(r, 2),
                grantee: cell(r, 3),
                grantable: yes(r, 4),
                privileges: if all {
                    vec![]
                } else {
                    cell(r, 5).unwrap_or_default().split(',').filter(|p| !p.is_empty()).map(str::to_owned).collect()
                },
            };
            if grant.column.is_some() {
                a.column_grants.push(grant);
            } else if let Some(acl) = &mut a.acl {
                acl.push(grant);
            }
        }
        let policies = rows
            .policies
            .iter()
            .filter_map(|r| {
                let roles: Vec<String> = cell(r, 4).and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
                Some((
                    cell(r, 0)?,
                    PgPolicy {
                        name: cell(r, 1)?,
                        permissive: yes(r, 2),
                        command: cell(r, 3).unwrap_or_default(),
                        roles,
                        using: cell(r, 5),
                        check: cell(r, 6),
                    },
                ))
            })
            .collect();
        let default_privileges = rows
            .default_privileges
            .iter()
            .filter_map(|r| {
                Some(PgDefaultPrivilege {
                    role: cell(r, 0)?,
                    object_type: cell(r, 1)?,
                    grant: PgGrant {
                        column: None,
                        grantee: cell(r, 2),
                        grantable: yes(r, 3),
                        privileges: if yes(r, 5) {
                            vec![]
                        } else {
                            cell(r, 4)
                                .unwrap_or_default()
                                .split(',')
                                .filter(|p| !p.is_empty())
                                .map(str::to_owned)
                                .collect()
                        },
                    },
                })
            })
            .collect();
        let publications = rows
            .publications
            .iter()
            .filter_map(|r| {
                type Member = (String, Option<String>, Option<Vec<String>>);
                let tables: Vec<Member> = cell(r, 4).and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
                Some(PgPublication {
                    name: cell(r, 0)?,
                    owner: cell(r, 1)?,
                    publish: cell(r, 2).unwrap_or_default(),
                    via_root: yes(r, 3),
                    tables,
                    whole_schema: yes(r, 5),
                })
            })
            .collect();
        PgSchema {
            access,
            policies,
            default_privileges,
            publications,
            name: name.to_owned(),
            extensions: rows.extensions.iter().filter_map(|r| pair(r, 0)).collect(),
            types,
            functions: rows
                .functions
                .iter()
                .map(|r| PgFunction {
                    oid: cell(r, 0).unwrap_or_default(),
                    schema: name.to_owned(),
                    name: cell(r, 1).unwrap_or_default(),
                    kind: cell(r, 2).unwrap_or_default(),
                    arguments: cell(r, 3).unwrap_or_default(),
                    definition: cell(r, 4).unwrap_or_default().trim_end().to_owned(),
                    comment: cell(r, 5),
                })
                .collect(),
            sequences: rows
                .sequences
                .iter()
                .filter_map(|r| {
                    let seq = cell(r, 0)?;
                    Some(PgSequence {
                        column: String::new(),
                        schema: name.to_owned(),
                        last_value: cell(r, 1).and_then(|v| v.parse().ok()),
                        options: PgSeqOptions::from_cells(r, 2),
                        usage: PgSeqUse::Default,
                        name: seq,
                    })
                })
                .filter(|s| !used.contains(&(s.schema.clone(), s.name.clone())))
                .collect(),
            relations,
            dependencies: rows.dependencies.iter().filter_map(|r| Some((pair(r, 0)?, pair(r, 2)?))).collect(),
        }
    }

    fn plan(&self) -> Plan {
        let mut index: HashMap<(&str, &str), Obj> = HashMap::new();
        for (i, t) in self.types.iter().enumerate() {
            index.insert(("t", &t.oid), Obj::Type(i));
        }
        for (i, f) in self.functions.iter().enumerate() {
            index.insert(("f", &f.oid), Obj::Func(i));
        }
        for (i, (oid, _)) in self.relations.iter().enumerate() {
            index.insert(("r", oid), Obj::Rel(i));
        }
        let edges: Vec<(Obj, Obj)> = self
            .dependencies
            .iter()
            .filter_map(|((k1, o1), (k2, o2))| {
                Some((*index.get(&(k1.as_str(), o1.as_str()))?, *index.get(&(k2.as_str(), o2.as_str()))?))
            })
            .filter(|(a, b)| a != b)
            .collect();

        // Types and functions that need a table or view (`RETURNS SETOF table`, a SQL-standard
        // body reading a table) wait until the tables exist, like the views.
        let mut late: HashSet<Obj> = HashSet::new();
        loop {
            let more: Vec<Obj> = edges
                .iter()
                .filter(|(a, _)| !matches!(a, Obj::Rel(_)) && !late.contains(a))
                .filter(|(_, b)| matches!(b, Obj::Rel(_)) || late.contains(b))
                .map(|(a, _)| *a)
                .collect();
            if more.is_empty() {
                break;
            }
            late.extend(more);
        }
        let views = self.relations.iter().enumerate().filter(|(_, (_, r))| r.is_view()).map(|(i, _)| Obj::Rel(i));
        let candidates: Vec<Obj> =
            (0..self.types.len()).map(Obj::Type).chain((0..self.functions.len()).map(Obj::Func)).chain(views).collect();
        let sorted = |set: Vec<Obj>| -> Vec<Obj> {
            let pos: HashMap<Obj, usize> = set.iter().enumerate().map(|(i, o)| (*o, i)).collect();
            let mut needs = vec![Vec::new(); set.len()];
            for (a, b) in &edges {
                if let (Some(&i), Some(&j)) = (pos.get(a), pos.get(b)) {
                    needs[i].push(j);
                }
            }
            topo(&needs).into_iter().map(|i| set[i]).collect()
        };
        let (late_objs, early_objs): (Vec<Obj>, Vec<Obj>) =
            candidates.into_iter().partition(|o: &Obj| matches!(o, Obj::Rel(_)) || late.contains(o));

        let tables: Vec<usize> = (0..self.relations.len()).filter(|&i| !self.relations[i].1.is_view()).collect();
        let needs: Vec<Vec<usize>> = tables
            .iter()
            .map(|&i| {
                let r = &self.relations[i].1;
                let parents: Vec<&(String, String)> = r.partition_of.iter().chain(&r.inherits).collect();
                tables
                    .iter()
                    .enumerate()
                    .filter(|&(_, &j)| {
                        let p = &self.relations[j].1;
                        parents.iter().any(|(s, n)| *s == p.schema && *n == p.name)
                    })
                    .map(|(k, _)| k)
                    .collect()
            })
            .collect();
        Plan {
            early: sorted(early_objs),
            tables: topo(&needs).into_iter().map(|k| tables[k]).collect(),
            late: sorted(late_objs),
        }
    }

    fn create(&self, o: Obj) -> Vec<String> {
        match o {
            Obj::Type(i) => self.types[i].create(),
            Obj::Func(i) => vec![self.functions[i].definition.clone()],
            // A materialized view's indexes come with it.
            Obj::Rel(i) => {
                let r = &self.relations[i].1;
                let mut out = r.create(false);
                out.extend(r.indexes.iter().cloned());
                out
            }
        }
    }

    fn drop(&self, o: Obj) -> String {
        match o {
            Obj::Type(i) => self.types[i].drop(),
            Obj::Func(i) => self.functions[i].drop(),
            Obj::Rel(i) => {
                let r = &self.relations[i].1;
                let what = if r.kind == "m" { "MATERIALIZED VIEW" } else { "VIEW" };
                format!("DROP {what} IF EXISTS {}", r.qualified())
            }
        }
    }

    /// Drops what the dump creates, so it restores over an earlier restore: views and what needs
    /// tables (reverse order), the tables in one statement (foreign keys and partitions between
    /// them don't block it), the schema's sequences, then types and functions (reverse order).
    fn drops(&self, plan: &Plan) -> Vec<String> {
        let mut out: Vec<String> = plan.late.iter().rev().map(|&o| self.drop(o)).collect();
        if !plan.tables.is_empty() {
            let names: Vec<String> = plan.tables.iter().map(|&i| self.relations[i].1.qualified()).collect();
            out.push(format!("DROP TABLE IF EXISTS {}", names.join(", ")));
        }
        let mut all: Vec<(String, String)> =
            self.relations.iter().flat_map(|(_, r)| r.default_sequence_names()).collect();
        all.extend(self.sequences.iter().map(|s| (s.schema.clone(), s.name.clone())));
        let mut seqs: Vec<String> = Vec::new();
        for (s, n) in all.iter().filter(|(s, _)| *s == self.name) {
            let q = qualify(s, n);
            if !seqs.contains(&q) {
                seqs.push(q);
            }
        }
        if !seqs.is_empty() {
            out.push(format!("DROP SEQUENCE IF EXISTS {}", seqs.join(", ")));
        }
        out.extend(plan.early.iter().rev().map(|&o| self.drop(o)));
        out
    }

    fn comments(&self) -> Vec<String> {
        let mut out: Vec<String> = self.types.iter().filter_map(PgType::comment_sql).collect();
        out.extend(self.functions.iter().filter_map(PgFunction::comment_sql));
        out.extend(self.relations.iter().flat_map(|(_, r)| r.comments()));
        out
    }

    /// How ALTER / GRANT name an access entry's object (e.g. `TABLE "s"."t"`), when the dump
    /// creates it: (ALTER, GRANT).
    fn access_target(&self, a: &PgAccess) -> Option<(String, String)> {
        let same = |s: String| Some((s.clone(), s));
        match a.kind.as_str() {
            "n" => same(format!("SCHEMA {}", quote_ansi(&self.name))),
            "r" => {
                let r = &self.relations.iter().find(|(oid, _)| *oid == a.oid)?.1;
                let what = match r.kind.as_str() {
                    "v" => "VIEW",
                    "m" => "MATERIALIZED VIEW",
                    _ => "TABLE",
                };
                Some((format!("{what} {}", r.qualified()), format!("TABLE {}", r.qualified())))
            }
            "s" => {
                let n = &a.name;
                let mine = |s: &PgSequence| s.schema == self.name && s.name == *n;
                let created =
                    self.sequences.iter().any(mine) || self.relations.iter().any(|(_, r)| r.sequences.iter().any(mine));
                created.then(|| format!("SEQUENCE {}", qualify(&self.name, n))).and_then(same)
            }
            "f" => {
                let f = self.functions.iter().find(|f| f.oid == a.oid)?;
                same(format!("{} {}", f.what(), f.signature()))
            }
            "T" => {
                let t = self.types.iter().find(|t| t.oid == a.oid)?;
                same(format!("{} {}", t.what(), t.qualified()))
            }
            _ => None,
        }
    }

    /// Owners first (a table's new owner also takes its serial / identity sequences, and owns
    /// the ACL entries the grants rebuild), then the grants.
    fn privileges(&self) -> Vec<String> {
        let targets: Vec<(&PgAccess, (String, String))> =
            self.access.iter().filter_map(|a| Some((a, self.access_target(a)?))).collect();
        let mut out: Vec<String> = targets.iter().filter_map(|(a, (alter, _))| a.owner_sql(alter)).collect();
        out.extend(targets.iter().flat_map(|(a, (_, on))| a.grants_sql(on)));
        out
    }

    /// ENABLE / FORCE ROW LEVEL SECURITY and the policies of the tables.
    fn row_security(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (oid, r) in self.relations.iter().filter(|(_, r)| !r.is_view()) {
            let q = r.qualified();
            if let Some(a) = self.access.iter().find(|a| a.kind == "r" && a.oid == *oid) {
                if a.row_security {
                    out.push(format!("ALTER TABLE {q} ENABLE ROW LEVEL SECURITY"));
                }
                if a.force_row_security {
                    out.push(format!("ALTER TABLE {q} FORCE ROW LEVEL SECURITY"));
                }
            }
            out.extend(self.policies.iter().filter(|(t, _)| t == oid).map(|(_, p)| p.sql(&q)));
        }
        out
    }

    fn sequence_values(&self) -> Vec<String> {
        self.sequences
            .iter()
            .filter_map(|s| {
                let v = s.last_value?;
                Some(format!("SELECT pg_catalog.setval({}, {v}, true)", lit(&s.qualified())))
            })
            .collect()
    }

    /// The dump in order: parts (title, statements) before the tables, the tables (index in
    /// `relations`, each written with its data), the parts after them.
    fn parts(&self) -> (Parts, Vec<usize>, Parts) {
        let plan = self.plan();
        let mut schema = vec![format!("CREATE SCHEMA IF NOT EXISTS {}", quote_ansi(&self.name))];
        schema.extend(self.drops(&plan));
        let before = vec![
            ("Schema, and what this dump recreates dropped first", schema),
            (
                "Extensions",
                self.extensions
                    .iter()
                    .map(|(e, s)| {
                        format!("CREATE EXTENSION IF NOT EXISTS {} WITH SCHEMA {}", quote_ansi(e), quote_ansi(s))
                    })
                    .collect(),
            ),
            ("Sequences", self.sequences.iter().map(PgSequence::create).collect()),
            ("Types and functions", plan.early.iter().flat_map(|&o| self.create(o)).collect()),
        ];
        let tables: Vec<&PgRelation> = plan.tables.iter().map(|&i| &self.relations[i].1).collect();
        let after = vec![
            ("Sequence values", self.sequence_values()),
            ("Foreign keys", tables.iter().flat_map(|r| r.foreign_keys()).collect()),
            ("Indexes", tables.iter().flat_map(|r| r.indexes.clone()).collect()),
            ("Views", plan.late.iter().flat_map(|&o| self.create(o)).collect()),
            ("Triggers", self.relations.iter().flat_map(|(_, r)| r.triggers.clone()).collect()),
            ("Comments", self.comments()),
            ("Owners and privileges", self.privileges()),
            ("Row-level security", self.row_security()),
            ("Default privileges", self.default_privileges.iter().filter_map(|d| d.sql(&self.name)).collect()),
            ("Publications", self.publications.iter().map(|p| p.sql(&self.name)).collect()),
        ];
        (before, plan.tables, after)
    }
}

/// Types the exporter reads exactly in the binary format sqlx receives.
const NATIVE_TYPES: [&str; 18] = [
    "boolean",
    "smallint",
    "integer",
    "bigint",
    "real",
    "double precision",
    "numeric",
    "text",
    "character varying",
    "character",
    "uuid",
    "timestamp without time zone",
    "timestamp with time zone",
    "date",
    "time without time zone",
    "json",
    "jsonb",
    "bytea",
];

/// A column in the SELECT that reads a table's rows for the dump. Other types (enums, domains,
/// composites, ranges, arrays, intervals, network types...) are read in their text form, which
/// the INSERT gives back to the same type as an untyped literal.
fn select_column(c: &PgColumn) -> String {
    let name = quote_ansi(&c.name);
    let base = c.data_type.split('(').next().unwrap_or_default().trim_end();
    if NATIVE_TYPES.contains(&base) && !c.data_type.ends_with("[]") { name } else { format!("{name}::text AS {name}") }
}

async fn write_part(w: &mut BufWriter<File>, title: &str, statements: &[String]) -> Result<()> {
    if statements.is_empty() {
        return Ok(());
    }
    w.write_all(section(title).as_bytes()).await?;
    for s in statements {
        w.write_all(format!("{s};\n").as_bytes()).await?;
    }
    w.write_all(b"\n").await?;
    Ok(())
}

impl Session {
    /// Reads what a dump of the schema creates.
    async fn pg_schema(&self, ns: &str) -> Result<PgSchema> {
        let b = [ns];
        let mut relations = Vec::new();
        for r in self.meta_strings(PG_RELATIONS, &b).await? {
            let (Some(oid), Some(name)) = (cell(&r, 0), cell(&r, 1)) else { continue };
            relations.push((oid, self.pg_relation(ns, &name).await?));
        }
        let version: u32 = self
            .meta_strings("SELECT current_setting('server_version_num')", &[])
            .await?
            .first()
            .and_then(|r| cell(r, 0))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let rows = PgSchemaRows {
            extensions: self.meta_strings(PG_EXTENSIONS, &b).await?,
            types: self.meta_strings(PG_TYPES, &b).await?,
            enum_labels: self.meta_strings(PG_ENUM_LABELS, &b).await?,
            type_attributes: self.meta_strings(PG_TYPE_ATTRIBUTES, &b).await?,
            domain_checks: self.meta_strings(PG_DOMAIN_CHECKS, &b).await?,
            ranges: self.meta_strings(PG_RANGES, &b).await?,
            functions: self.meta_strings(PG_FUNCTIONS, &b).await?,
            sequences: self.meta_strings(PG_FREE_SEQUENCES, &b).await?,
            dependencies: self.meta_strings(PG_DEPENDENCIES, &b).await?,
            access: self.meta_strings(PG_ACCESS, &b).await?,
            grants: self.meta_strings(PG_GRANTS, &b).await?,
            policies: self.meta_strings(PG_POLICIES, &b).await?,
            default_privileges: self.meta_strings(PG_DEFAULT_PRIVILEGES, &b).await?,
            publications: if version >= 150000 { self.meta_strings(PG_PUBLICATIONS, &b).await? } else { Vec::new() },
        };
        Ok(PgSchema::new(ns, relations, rows))
    }

    /// Postgres dump body (see `HEADER`): returns the number of rows written.
    pub(super) async fn dump_postgres(&self, ns: &str, include_data: bool, w: &mut BufWriter<File>) -> Result<u64> {
        let schema = self.pg_schema(ns).await?;
        let (before, tables, after) = schema.parts();
        // Function bodies can name tables created later.
        w.write_all(b"SET LOCAL check_function_bodies = false;\n\n").await?;
        for (title, statements) in &before {
            write_part(w, title, statements).await?;
        }

        let mut total = 0;
        for i in tables {
            let rel = &schema.relations[i].1;
            write_part(w, &rel.name, &rel.create(false)).await?;
            if !include_data {
                continue;
            }
            // Generated columns can't be inserted into: the server computes them again.
            let columns: Vec<String> =
                rel.columns.iter().filter(|c| c.generated.is_empty()).map(select_column).collect();
            // A partitioned table holds no rows (they're in its partitions), only its sequences.
            if !columns.is_empty() && rel.kind != "p" {
                let mut f = Formatter {
                    format: ExportFormat::Sql,
                    dialect: Dialect::Postgres,
                    target: rel.qualified(),
                    columns: vec![],
                    batch: vec![],
                    first: true,
                    overriding: rel.columns.iter().any(|c| c.identity == "a"),
                    csv_safe: false,
                };
                // ONLY: an inheritance parent's rows, without its children's (dumped with them).
                let sql = format!("SELECT {} FROM ONLY {}", columns.join(", "), rel.qualified());
                total += self.stream_rows(sql, vec![], &mut f, w, "").await?;
            }
            for s in rel.sequence_values() {
                w.write_all(format!("{s};\n").as_bytes()).await?;
            }
            w.write_all(b"\n").await?;
        }

        for (title, statements) in &after {
            if *title == "Sequence values" && !include_data {
                continue;
            }
            write_part(w, title, statements).await?;
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(cells: &[Option<&str>]) -> Vec<Option<String>> {
        cells.iter().map(|c| c.map(str::to_owned)).collect()
    }

    fn rel(name: &str, kind: &str) -> PgRelation {
        PgRelation { schema: "app".into(), name: name.into(), kind: kind.into(), populated: true, ..Default::default() }
    }

    /// app: enum mood, domain good_mood over it, composite a_price using the domain (listed out
    /// of order), function is_even (in good_mood's CHECK), count_happy (reads view happy),
    /// procedure stamp; table item, materialized view big on view happy on item; partitioned
    /// event with a partition; base and its child.
    fn schema() -> PgSchema {
        let mut item = rel("item", "r");
        item.triggers =
            vec!["CREATE TRIGGER t BEFORE INSERT ON app.item FOR EACH ROW EXECUTE FUNCTION app.stamp()".into()];
        item.sequences = vec![PgSequence {
            column: "n".into(),
            schema: "app".into(),
            name: "item_n_seq".into(),
            usage: PgSeqUse::Owned,
            last_value: Some(3),
            options: None,
        }];
        let mut happy = rel("happy", "v");
        happy.view_def = Some(" SELECT 1;".into());
        let mut big = rel("big", "m");
        big.view_def = Some(" SELECT 2".into());
        big.indexes = vec!["CREATE INDEX big_i ON app.big USING btree (x)".into()];
        let mut event = rel("event", "p");
        event.partition_key = Some("RANGE (at)".into());
        let mut part = rel("a_event_2025", "r");
        part.partition_of = Some(("app".into(), "event".into()));
        part.partition_bound = Some("FOR VALUES FROM ('2025-01-01') TO ('2026-01-01')".into());
        let mut child = rel("a_child", "r");
        child.inherits = vec![("app".into(), "base".into())];
        let relations = vec![
            ("10".into(), child),
            ("11".into(), part),
            ("12".into(), rel("base", "r")),
            ("13".into(), big),
            ("14".into(), event),
            ("15".into(), happy),
            ("16".into(), item),
        ];
        let dep = |a: &str, b: &str, c: &str, d: &str| row(&[Some(a), Some(b), Some(c), Some(d)]);
        let int_seq = [Some("integer"), Some("1"), Some("1"), Some("1"), Some("2147483647"), Some("1"), Some("NO")];
        PgSchema::new(
            "app",
            relations,
            PgSchemaRows {
                extensions: vec![row(&[Some("citext"), Some("public")])],
                types: vec![
                    row(&[
                        Some("1"),
                        Some("good_mood"),
                        Some("d"),
                        None,
                        Some("app.mood"),
                        Some("'ok'::app.mood"),
                        Some("YES"),
                    ]),
                    row(&[Some("2"), Some("mood"), Some("e"), Some("How it feels")]),
                    row(&[Some("3"), Some("a_price"), Some("c")]),
                ],
                enum_labels: vec![row(&[Some("2"), Some("sad")]), row(&[Some("2"), Some("it's ok")])],
                type_attributes: vec![
                    row(&[Some("3"), Some("amount"), Some("numeric")]),
                    row(&[Some("3"), Some("feel"), Some("app.good_mood"), Some("pg_catalog"), Some("C")]),
                ],
                domain_checks: vec![
                    row(&[Some("1"), Some("even"), Some("CHECK (app.is_even(length(VALUE::text)))"), Some("YES")]),
                    row(&[Some("1"), Some("late"), Some("CHECK (VALUE <> 'sad'::app.mood) NOT VALID"), Some("NO")]),
                ],
                functions: vec![
                    row(&[Some("20"), Some("count_happy"), Some("f"), Some(""), Some("CREATE FUNCTION count_happy\n")]),
                    row(&[
                        Some("21"),
                        Some("is_even"),
                        Some("f"),
                        Some("n integer"),
                        Some("CREATE FUNCTION is_even\n"),
                    ]),
                    row(&[
                        Some("22"),
                        Some("stamp"),
                        Some("p"),
                        Some("x text"),
                        Some("CREATE PROCEDURE stamp"),
                        Some("it's"),
                    ]),
                ],
                sequences: vec![
                    row(&[Some("item_n_seq"), Some("3")]),
                    row(&[&[Some("ticket"), Some("7")][..], &int_seq[..]].concat()),
                ],
                dependencies: vec![
                    dep("t", "1", "t", "2"),
                    dep("t", "1", "f", "21"),
                    dep("t", "3", "t", "1"),
                    dep("f", "20", "r", "15"),
                    dep("r", "15", "r", "16"),
                    dep("r", "13", "r", "15"),
                    dep("r", "16", "t", "1"),
                    dep("t", "99", "t", "1"),
                ],
                // kind, oid, name, owner, has an ACL, owned sequence, row security, forced.
                access: vec![
                    row(&[Some("n"), Some("100"), Some("app"), Some("app_owner"), Some("NO"), Some("NO")]),
                    row(&[Some("T"), Some("2"), Some("mood"), Some("bob"), Some("NO"), Some("NO")]),
                    row(&[Some("f"), Some("21"), Some("is_even"), Some("bob"), Some("YES"), Some("NO")]),
                    row(&[Some("r"), Some("15"), Some("happy"), Some("viewer"), Some("NO"), Some("NO")]),
                    row(&[
                        Some("r"),
                        Some("16"),
                        Some("item"),
                        Some("o'wner"),
                        Some("YES"),
                        Some("NO"),
                        Some("YES"),
                        Some("YES"),
                    ]),
                    row(&[Some("r"), Some("99"), Some("from_extension"), Some("bob"), Some("YES"), Some("NO")]),
                    row(&[Some("s"), Some("30"), Some("item_n_seq"), Some("o'wner"), Some("YES"), Some("YES")]),
                    row(&[Some("s"), Some("31"), Some("ticket"), Some("bob"), Some("NO"), Some("NO")]),
                    row(&[Some("s"), Some("32"), Some("elsewhere"), Some("bob"), Some("NO"), Some("NO")]),
                ],
                // kind, oid, column, grantee, grantable, privileges, all.
                grants: vec![
                    row(&[Some("f"), Some("21"), None, Some("bob"), Some("NO"), Some("EXECUTE"), Some("YES")]),
                    row(&[Some("r"), Some("16"), None, Some("o'wner"), Some("NO"), Some("x"), Some("YES")]),
                    row(&[Some("r"), Some("16"), None, None, Some("NO"), Some("SELECT"), Some("NO")]),
                    row(&[
                        Some("r"),
                        Some("16"),
                        None,
                        Some("rea$$der"),
                        Some("YES"),
                        Some("INSERT,UPDATE"),
                        Some("NO"),
                    ]),
                    row(&[Some("r"), Some("16"), Some("n"), Some("rea$$der"), Some("NO"), Some("UPDATE,BOGUS"), None]),
                    row(&[Some("r"), Some("16"), Some("n"), Some("bob"), Some("NO"), Some("BOGUS"), None]),
                    row(&[Some("r"), Some("99"), None, Some("bob"), Some("NO"), Some("SELECT"), None]),
                ],
                // table oid, name, permissive, command, roles, USING, WITH CHECK.
                policies: vec![
                    row(&[
                        Some("16"),
                        Some("own rows"),
                        Some("YES"),
                        Some("r"),
                        Some(r#"["rea$$der", "bob"]"#),
                        Some("(n > 0)"),
                    ]),
                    row(&[Some("16"), Some("no_13"), Some("NO"), Some("*"), None, None, Some("(n <> 13)")]),
                ],
                ..Default::default()
            },
        )
    }

    fn statements(parts: &Parts, title: &str) -> Vec<String> {
        parts.iter().find(|(t, _)| *t == title).map(|(_, s)| s.clone()).unwrap_or_default()
    }

    #[test]
    fn types_and_functions_come_in_dependency_order() {
        let s = schema();
        let (before, tables, after) = s.parts();
        assert_eq!(
            statements(&before, "Types and functions"),
            [
                "CREATE TYPE \"app\".\"mood\" AS ENUM ('sad', 'it''s ok')",
                "CREATE FUNCTION is_even",
                "CREATE DOMAIN \"app\".\"good_mood\" AS app.mood DEFAULT 'ok'::app.mood NOT NULL\n    \
                 CONSTRAINT \"even\" CHECK (app.is_even(length(VALUE::text)))",
                "ALTER DOMAIN \"app\".\"good_mood\" ADD CONSTRAINT \"late\" CHECK (VALUE <> 'sad'::app.mood) NOT VALID",
                "CREATE TYPE \"app\".\"a_price\" AS (\n    \"amount\" numeric,\n    \
                 \"feel\" app.good_mood COLLATE \"pg_catalog\".\"C\"\n)",
                "CREATE PROCEDURE stamp",
            ]
        );
        // Parents first; the views (on views) and the function reading one come after the data.
        let names: Vec<&str> = tables.iter().map(|&i| s.relations[i].1.name.as_str()).collect();
        assert_eq!(names, ["base", "a_child", "event", "a_event_2025", "item"]);
        assert_eq!(
            statements(&after, "Views"),
            [
                "CREATE VIEW \"app\".\"happy\" AS\nSELECT 1",
                "CREATE FUNCTION count_happy",
                "CREATE MATERIALIZED VIEW \"app\".\"big\" AS\nSELECT 2",
                "CREATE INDEX big_i ON app.big USING btree (x)",
            ]
        );
        assert_eq!(statements(&after, "Triggers").len(), 1);
        assert!(statements(&after, "Indexes").is_empty(), "the view's index comes with it");
        assert_eq!(
            statements(&before, "Extensions"),
            ["CREATE EXTENSION IF NOT EXISTS \"citext\" WITH SCHEMA \"public\""]
        );
        // The serial sequence comes with its table; the free one on its own, with its value.
        assert_eq!(statements(&before, "Sequences"), ["CREATE SEQUENCE IF NOT EXISTS \"app\".\"ticket\" AS integer"]);
        assert_eq!(statements(&after, "Sequence values"), ["SELECT pg_catalog.setval('\"app\".\"ticket\"', 7, true)"]);
        assert_eq!(
            statements(&after, "Comments"),
            [
                "COMMENT ON TYPE \"app\".\"mood\" IS 'How it feels'",
                "COMMENT ON PROCEDURE \"app\".\"stamp\"(x text) IS 'it''s'",
            ]
        );
    }

    #[test]
    fn drops_run_in_reverse_order() {
        let (before, _, _) = schema().parts();
        assert_eq!(
            statements(&before, "Schema, and what this dump recreates dropped first"),
            [
                "CREATE SCHEMA IF NOT EXISTS \"app\"",
                "DROP MATERIALIZED VIEW IF EXISTS \"app\".\"big\"",
                "DROP FUNCTION IF EXISTS \"app\".\"count_happy\"()",
                "DROP VIEW IF EXISTS \"app\".\"happy\"",
                "DROP TABLE IF EXISTS \"app\".\"base\", \"app\".\"a_child\", \"app\".\"event\", \
                 \"app\".\"a_event_2025\", \"app\".\"item\"",
                "DROP SEQUENCE IF EXISTS \"app\".\"item_n_seq\", \"app\".\"ticket\"",
                "DROP PROCEDURE IF EXISTS \"app\".\"stamp\"(x text)",
                "DROP TYPE IF EXISTS \"app\".\"a_price\"",
                "DROP DOMAIN IF EXISTS \"app\".\"good_mood\"",
                "DROP FUNCTION IF EXISTS \"app\".\"is_even\"(n integer)",
                "DROP TYPE IF EXISTS \"app\".\"mood\"",
            ]
        );
    }

    #[test]
    fn ranges_and_hostile_names() {
        let t = PgType {
            schema: "s\"x".into(),
            name: "r'; DROP".into(),
            kind: "r".into(),
            range: Some(PgRange {
                subtype: "double precision".into(),
                subdiff: Some(("pg_catalog".into(), "float8mi".into())),
                multirange: Some(("s\"x".into(), "r_multirange".into())),
                ..Default::default()
            }),
            comment: Some("a\n-- b".into()),
            ..Default::default()
        };
        assert_eq!(
            t.create(),
            ["CREATE TYPE \"s\"\"x\".\"r'; DROP\" AS RANGE (SUBTYPE = double precision, \
              SUBTYPE_DIFF = \"pg_catalog\".\"float8mi\", MULTIRANGE_TYPE_NAME = \"s\"\"x\".\"r_multirange\")"]
        );
        assert_eq!(t.drop(), "DROP TYPE IF EXISTS \"s\"\"x\".\"r'; DROP\"");
        assert_eq!(t.comment_sql().unwrap(), "COMMENT ON TYPE \"s\"\"x\".\"r'; DROP\" IS 'a\n-- b'");
        let e = PgType { kind: "e".into(), labels: vec!["x'); DROP TABLE t; --".into()], ..t.clone() };
        assert_eq!(e.create(), ["CREATE TYPE \"s\"\"x\".\"r'; DROP\" AS ENUM ('x''); DROP TABLE t; --')"]);
        assert!(PgType { range: None, ..t }.create().is_empty());
    }

    #[test]
    fn owners_grants_and_row_security() {
        let (before, _, after) = schema().parts();
        assert!(before.iter().all(|(_, s)| s.iter().all(|s| !s.contains("OWNER TO"))));
        let owner =
            |role: &str, what: &str| if_role(role, true, &format!("ALTER {what} OWNER TO {}", quote_ansi(role)));
        let grant = |role: &str, sql: &str| if_role(role, false, sql);
        let item = "TABLE \"app\".\"item\"";
        // Owners first, then the ACLs; the serial sequence's owner follows its table, the
        // relation and sequence the dump doesn't create are left out.
        assert_eq!(
            statements(&after, "Owners and privileges"),
            [
                owner("app_owner", "SCHEMA \"app\""),
                owner("bob", "TYPE \"app\".\"mood\""),
                owner("bob", "FUNCTION \"app\".\"is_even\"(n integer)"),
                owner("viewer", "VIEW \"app\".\"happy\""),
                owner("o'wner", item),
                owner("bob", "SEQUENCE \"app\".\"ticket\""),
                "REVOKE ALL ON FUNCTION \"app\".\"is_even\"(n integer) FROM PUBLIC".into(),
                grant("bob", "REVOKE ALL ON FUNCTION \"app\".\"is_even\"(n integer) FROM \"bob\""),
                grant("bob", "GRANT ALL ON FUNCTION \"app\".\"is_even\"(n integer) TO \"bob\""),
                format!("REVOKE ALL ON {item} FROM PUBLIC"),
                grant("o'wner", &format!("REVOKE ALL ON {item} FROM \"o'wner\"")),
                grant("o'wner", &format!("GRANT ALL ON {item} TO \"o'wner\"")),
                format!("GRANT SELECT ON {item} TO PUBLIC"),
                grant("rea$$der", &format!("GRANT INSERT, UPDATE ON {item} TO \"rea$$der\" WITH GRANT OPTION")),
                grant("rea$$der", &format!("GRANT UPDATE (\"n\") ON {item} TO \"rea$$der\"")),
                "REVOKE ALL ON SEQUENCE \"app\".\"item_n_seq\" FROM PUBLIC".into(),
                grant("o'wner", "REVOKE ALL ON SEQUENCE \"app\".\"item_n_seq\" FROM \"o'wner\""),
            ]
        );
        let own_rows = "DECLARE r text; BEGIN SELECT string_agg(pg_catalog.quote_ident(u.n), ', ' ORDER BY u.i) \
            INTO r FROM unnest(ARRAY['rea$$der', 'bob']::text[]) WITH ORDINALITY u(n, i) \
            WHERE EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = u.n); IF r IS NOT NULL THEN \
            EXECUTE 'CREATE POLICY \"own rows\" ON \"app\".\"item\" AS PERMISSIVE FOR SELECT TO ' || r || \
            ' USING ((n > 0))'; END IF; END";
        assert_eq!(
            statements(&after, "Row-level security"),
            [
                "ALTER TABLE \"app\".\"item\" ENABLE ROW LEVEL SECURITY".to_owned(),
                "ALTER TABLE \"app\".\"item\" FORCE ROW LEVEL SECURITY".into(),
                format!("DO {}", lit(own_rows)),
                "CREATE POLICY \"no_13\" ON \"app\".\"item\" AS RESTRICTIVE FOR ALL TO PUBLIC WITH CHECK ((n <> 13))"
                    .into(),
            ]
        );
        let titles: Vec<&str> = after.iter().map(|(t, _)| *t).collect();
        assert!(titles.ends_with(&[
            "Comments",
            "Owners and privileges",
            "Row-level security",
            "Default privileges",
            "Publications"
        ]));
    }

    #[test]
    fn role_names_stay_inside_their_literals() {
        assert_eq!(
            if_role("x'; DROP", false, "GRANT SELECT ON TABLE t TO \"x'; DROP\""),
            "DO 'BEGIN IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = ''x''''; DROP'') THEN \
             EXECUTE ''GRANT SELECT ON TABLE t TO \"x''''; DROP\"''; END IF; END'"
        );
        assert_eq!(
            if_role("a\"$$", true, "ALTER SCHEMA s OWNER TO \"a\"\"$$\""),
            "DO 'BEGIN IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = ''a\"$$'' \
             AND pg_catalog.pg_has_role(oid, ''MEMBER'')) THEN EXECUTE ''ALTER SCHEMA s OWNER TO \"a\"\"$$\"''; \
             END IF; END'"
        );
        let g = PgGrant {
            column: Some("c\"ol".into()),
            grantee: None,
            privileges: vec!["SELECT".into(), "INSERT; DROP TABLE t".into()],
            grantable: true,
        };
        assert_eq!(g.sql("TABLE t").unwrap(), "GRANT SELECT (\"c\"\"ol\") ON TABLE t TO PUBLIC WITH GRANT OPTION");
    }

    #[test]
    fn default_privileges_and_publications() {
        let d = PgDefaultPrivilege {
            role: "app'".into(),
            object_type: "r".into(),
            grant: PgGrant { grantee: Some("r\"o".into()), privileges: vec!["SELECT".into()], ..Default::default() },
        };
        assert_eq!(
            d.sql("s").unwrap(),
            "DO 'BEGIN IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = ''app'''''' \
             AND pg_catalog.pg_has_role(oid, ''MEMBER'')) AND EXISTS (SELECT 1 FROM pg_catalog.pg_roles \
             WHERE rolname = ''r\"o'') THEN EXECUTE ''ALTER DEFAULT PRIVILEGES FOR ROLE \"app''''\" IN SCHEMA \"s\" \
             GRANT SELECT ON TABLES TO \"r\"\"o\"''; END IF; END'"
        );
        // An object type ALTER DEFAULT PRIVILEGES ... IN SCHEMA can't take, or no privilege left.
        assert_eq!(PgDefaultPrivilege { object_type: "n".into(), ..d.clone() }.sql("s"), None);
        let unknown = PgGrant { privileges: vec!["DROP EVERYTHING".into()], ..Default::default() };
        assert_eq!(PgDefaultPrivilege { grant: unknown, ..d }.sql("s"), None);

        let p = PgPublication {
            name: "p'; DROP".into(),
            owner: "o".into(),
            publish: "insert".into(),
            via_root: false,
            tables: vec![
                ("t".into(), Some("v > 0".into()), Some(vec!["id".into(), "v\"".into()])),
                ("u".into(), None, None),
            ],
            whole_schema: true,
        };
        let sql = p.sql("s");
        // The statement is one literal: unquoting it gives back the members as written.
        assert!(sql.starts_with("DO '") && sql.ends_with('\''));
        let body = sql[4..sql.len() - 1].replace("''", "'");
        assert!(body.contains("pubname = 'p''; DROP'"), "{body}");
        let create = "CREATE PUBLICATION \"p'; DROP\" FOR TABLES IN SCHEMA \"s\", TABLE ONLY \"s\".\"t\" (\"id\", \"v\"\"\") \
                      WHERE (v > 0), TABLE ONLY \"s\".\"u\" WITH (publish = 'insert', publish_via_partition_root = false)";
        assert!(body.contains(&lit(create)), "{body}");
        assert!(body.contains("EXCEPTION WHEN insufficient_privilege OR feature_not_supported"), "{body}");
    }

    #[test]
    fn cycles_still_list_everything() {
        assert_eq!(topo(&[vec![1], vec![0], vec![]]), [2, 0, 1]);
        assert_eq!(topo(&[vec![2], vec![], vec![1]]), [1, 2, 0]);
    }
}
