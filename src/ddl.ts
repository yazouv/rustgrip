import { quoteIdent, type ColumnInfo, type DbKind, type ForeignKey, type IndexInfo } from "./api";
import { t } from "./i18n";

/** One line of the structure editor. `orig` is absent for a new column.
 *  `default` is always a SQL expression ('text', 0, CURRENT_TIMESTAMP...), "" = none. */
export interface ColumnDraft {
  key: string;
  orig?: ColumnInfo;
  name: string;
  type: string;
  nullable: boolean;
  default: string;
  dropped: boolean;
}

const isMy = (k: DbKind) => k === "mysql" || k === "mariadb";

/** MySQL 8 reports string defaults unquoted (MariaDB quotes them); rebuild a SQL expression. */
function mysqlDefaultExpr(c: ColumnInfo): string {
  const d = c.default;
  if (d === null) return "";
  const extra = (c.extra ?? "").toLowerCase();
  if (/^(null|current_timestamp(\(\d*\))?|now\(\))$/i.test(d)) return d;
  if (/^-?\d+(\.\d+)?$/.test(d) || /^'.*'$/s.test(d) || /^b'[01]*'$/.test(d)) return d;
  if (extra.includes("default_generated")) return `(${d})`;
  return `'${d.replace(/'/g, "''")}'`;
}

export function initialDefault(kind: DbKind, c: ColumnInfo): string {
  return isMy(kind) ? mysqlDefaultExpr(c) : (c.default ?? "");
}

export function draftFrom(kind: DbKind, c: ColumnInfo, i: number): ColumnDraft {
  return { key: `c${i}`, orig: c, name: c.name, type: c.dataType, nullable: c.nullable, default: initialDefault(kind, c), dropped: false };
}

/** MySQL MODIFY restates the whole column: carry over AUTO_INCREMENT / ON UPDATE. */
function mysqlExtra(c?: ColumnInfo): string {
  const e = (c?.extra ?? "").toLowerCase();
  const parts: string[] = [];
  if (e.includes("auto_increment")) parts.push("AUTO_INCREMENT");
  const onUpdate = /on update (current_timestamp(\(\d*\))?)/.exec(e);
  if (onUpdate) parts.push(`ON UPDATE ${onUpdate[1].toUpperCase()}`);
  return parts.length ? " " + parts.join(" ") : "";
}

export function columnDef(kind: DbKind, d: ColumnDraft): string {
  let s = `${quoteIdent(kind, d.name)} ${d.type.trim()}`;
  if (!d.nullable) s += " NOT NULL";
  else if (isMy(kind)) s += " NULL";
  if (d.default.trim()) s += ` DEFAULT ${d.default.trim()}`;
  if (isMy(kind)) s += mysqlExtra(d.orig);
  return s;
}

/** Can this dialect change type / NULL / DEFAULT of an existing column in place? */
export const canAlterColumn = (kind: DbKind) => kind !== "sqlite";

/** One foreign key of the structure editor. `orig` is absent for a new relation. */
export interface FkDraft {
  key: string;
  orig?: ForeignKey;
  name: string;
  columns: string[];
  refNamespace: string;
  refTable: string;
  refColumns: string[];
  onDelete: string;
  onUpdate: string;
  dropped: boolean;
}

export interface IndexDraft {
  key: string;
  orig?: IndexInfo;
  name: string;
  columns: string[];
  unique: boolean;
  dropped: boolean;
}

export const FK_ACTIONS = ["NO ACTION", "RESTRICT", "CASCADE", "SET NULL", "SET DEFAULT"] as const;

/** Identifier length limit (MySQL 64, Postgres 63). */
const clip = (n: string) => n.slice(0, 63);

export const defaultFkName = (table: string, columns: string[]) => clip(`fk_${table}_${columns.join("_")}`);
export const defaultIndexName = (table: string, columns: string[], unique: boolean) =>
  clip(`${unique ? "uq" : "idx"}_${table}_${columns.join("_")}`);

/** users.id -> user_id: a natural name for a new column pointing at another table. */
export function suggestFkColumn(refTable: string, refColumn: string): string {
  const singular = refTable.endsWith("ies") ? refTable.slice(0, -3) + "y" : refTable.length > 3 && refTable.endsWith("s") && !refTable.endsWith("ss") ? refTable.slice(0, -1) : refTable;
  return `${singular}_${refColumn || "id"}`;
}

export const fkFromMeta = (fk: ForeignKey, i: number): FkDraft => ({
  key: `f${i}`,
  orig: fk,
  name: fk.name,
  columns: fk.columns,
  refNamespace: fk.refNamespace,
  refTable: fk.refTable,
  refColumns: fk.refColumns,
  onDelete: fk.onDelete,
  onUpdate: fk.onUpdate,
  dropped: false,
});

export const indexFromMeta = (ix: IndexInfo, i: number): IndexDraft => ({ key: `i${i}`, orig: ix, name: ix.name, columns: ix.columns, unique: ix.unique, dropped: false });

export interface DdlPlan {
  statements: string[];
  /** Changes the dialect can't do in place; Apply stays disabled while there are any. */
  problems: string[];
  /** SQLite: the changes need a table rebuild, planned and run by the backend (statements is empty). */
  rebuild?: RebuildSpec;
}

/** What a SQLite table rebuild must change (src-tauri/src/rebuild.rs). Existing columns go by their
 *  current name (`orig`); only the changed fields are set. */
export interface RebuildSpec {
  columns: { orig?: string; name: string; type?: string; nullable?: boolean; default?: string }[];
  dropColumns: string[];
  dropForeignKeys: { columns: string[]; refTable: string }[];
  addForeignKeys: { columns: string[]; refTable: string; refColumns: string[]; onDelete: string; onUpdate: string }[];
  dropIndexes: string[];
  addIndexes: { name: string; columns: string[]; unique: boolean }[];
}

const columnChanges = (d: ColumnDraft) => {
  const o = d.orig!;
  return {
    type: d.type.trim() !== o.dataType,
    nullable: d.nullable !== o.nullable,
    default: d.default.trim() !== initialDefault("sqlite", o).trim(),
  };
};

/** SQLite can't change an existing column, add a relation to one, or drop a relation or a UNIQUE
 *  constraint in place: those need a table rebuild. */
function sqliteRebuild(drafts: ColumnDraft[], fks: FkDraft[], indexes: IndexDraft[], table: string): RebuildSpec | undefined {
  const newCols = new Set(drafts.filter((d) => !d.orig && !d.dropped).map((d) => d.name));
  const needed =
    drafts.some((d) => d.orig && !d.dropped && Object.values(columnChanges(d)).some(Boolean)) ||
    fks.some((f) => (f.orig ? f.dropped : !f.dropped && !(f.columns.length === 1 && newCols.has(f.columns[0])))) ||
    indexes.some((ix) => ix.orig && ix.dropped && !ix.orig.primary && ix.orig.name.startsWith("sqlite_autoindex"));
  if (!needed) return undefined;
  const columns: RebuildSpec["columns"] = [];
  for (const d of drafts) {
    if (d.dropped) continue;
    if (!d.orig) {
      if (d.name.trim()) columns.push({ name: d.name, type: d.type.trim(), nullable: d.nullable, default: d.default.trim() });
      continue;
    }
    const c = columnChanges(d);
    if (!c.type && !c.nullable && !c.default && d.name === d.orig.name) continue;
    columns.push({
      orig: d.orig.name,
      name: d.name,
      ...(c.type && { type: d.type.trim() }),
      ...(c.nullable && { nullable: d.nullable }),
      ...(c.default && { default: d.default.trim() }),
    });
  }
  return {
    columns,
    dropColumns: drafts.filter((d) => d.orig && d.dropped).map((d) => d.orig!.name),
    dropForeignKeys: fks.filter((f) => f.orig && f.dropped).map((f) => ({ columns: f.orig!.columns, refTable: f.orig!.refTable })),
    addForeignKeys: fks
      .filter((f) => !f.orig && !f.dropped)
      .map((f) => ({ columns: f.columns, refTable: f.refTable, refColumns: f.refColumns, onDelete: f.onDelete, onUpdate: f.onUpdate })),
    dropIndexes: indexes.filter((ix) => ix.orig && ix.dropped && !ix.orig.primary).map((ix) => ix.orig!.name),
    addIndexes: indexes
      .filter((ix) => !ix.orig && !ix.dropped && ix.columns.length)
      .map((ix) => ({ name: ix.name.trim() || defaultIndexName(table, ix.columns, ix.unique), columns: ix.columns, unique: ix.unique })),
  };
}

export function generateDdl(
  kind: DbKind,
  ns: string,
  table: string,
  drafts: ColumnDraft[],
  fks: FkDraft[] = [],
  indexes: IndexDraft[] = [],
): DdlPlan {
  const qualify = (n: string, tb: string) => (n ? `${quoteIdent(kind, n)}.${quoteIdent(kind, tb)}` : quoteIdent(kind, tb));
  const tbl = qualify(ns, table);
  const q = (n: string) => quoteIdent(kind, n);
  const list = (cols: string[]) => cols.map(q).join(", ");
  const out: string[] = [];
  const problems: string[] = [];
  const sqlite = kind === "sqlite";
  const rebuild = sqlite ? sqliteRebuild(drafts, fks, indexes, table) : undefined;

  const refClause = (f: FkDraft) => {
    const cols = f.refColumns.filter(Boolean);
    let s = `REFERENCES ${qualify(sqlite ? "" : f.refNamespace, f.refTable)}${cols.length ? ` (${list(cols)})` : ""}`;
    if (f.onDelete && f.onDelete !== "NO ACTION") s += ` ON DELETE ${f.onDelete}`;
    if (f.onUpdate && f.onUpdate !== "NO ACTION") s += ` ON UPDATE ${f.onUpdate}`;
    return s;
  };

  // 1. Drop relations and indexes first: they may depend on columns dropped below.
  for (const f of fks) {
    if (!f.orig || !f.dropped || rebuild) continue;
    if (sqlite) problems.push(t("SQLite can't drop the relation {columns} → {table} without rebuilding the table.", { columns: f.orig.columns.join(", "), table: f.orig.refTable }));
    else out.push(isMy(kind) ? `ALTER TABLE ${tbl} DROP FOREIGN KEY ${q(f.orig.name)}` : `ALTER TABLE ${tbl} DROP CONSTRAINT ${q(f.orig.name)}`);
  }
  for (const ix of indexes) {
    if (!ix.orig || !ix.dropped) continue;
    if (ix.orig.primary) problems.push(t("The primary key index can't be dropped from here."));
    else if (rebuild) continue;
    else if (ix.orig.name.startsWith("sqlite_autoindex")) problems.push(t("{name} belongs to a UNIQUE constraint; SQLite can't drop it without rebuilding the table.", { name: ix.orig.name }));
    else if (isMy(kind)) out.push(`DROP INDEX ${q(ix.orig.name)} ON ${tbl}`);
    else out.push(`DROP INDEX ${qualify(ns, ix.orig.name)}`);
  }

  // 2. Columns.
  for (const d of drafts) if (d.orig && d.dropped) out.push(`ALTER TABLE ${tbl} DROP COLUMN ${q(d.orig.name)}`);

  for (const d of drafts) {
    const o = d.orig;
    if (!o || d.dropped) continue;
    if (d.name !== o.name) out.push(`ALTER TABLE ${tbl} RENAME COLUMN ${q(o.name)} TO ${q(d.name)}`);
    if (!canAlterColumn(kind)) continue;
    const typeChanged = d.type.trim() !== o.dataType;
    const nullChanged = d.nullable !== o.nullable;
    const defChanged = d.default.trim() !== initialDefault(kind, o).trim();
    if (isMy(kind)) {
      if (typeChanged || nullChanged || defChanged) out.push(`ALTER TABLE ${tbl} MODIFY COLUMN ${columnDef(kind, d)}`);
    } else {
      const c = q(d.name);
      if (typeChanged) out.push(`ALTER TABLE ${tbl} ALTER COLUMN ${c} TYPE ${d.type.trim()} USING ${c}::${d.type.trim()}`);
      if (nullChanged) out.push(`ALTER TABLE ${tbl} ALTER COLUMN ${c} ${d.nullable ? "DROP" : "SET"} NOT NULL`);
      if (defChanged) out.push(d.default.trim() ? `ALTER TABLE ${tbl} ALTER COLUMN ${c} SET DEFAULT ${d.default.trim()}` : `ALTER TABLE ${tbl} ALTER COLUMN ${c} DROP DEFAULT`);
    }
  }

  // SQLite can only declare a foreign key inline, on a column being added.
  const newCols = new Set(drafts.filter((d) => !d.orig && !d.dropped).map((d) => d.name));
  const inline = new Map<string, FkDraft>();
  for (const f of fks) {
    if (f.orig || f.dropped) continue;
    if (sqlite && !rebuild) {
      if (f.columns.length === 1 && newCols.has(f.columns[0])) inline.set(f.columns[0], f);
      else problems.push(t("SQLite can't add a relation to the existing column {columns}: create it on a new column instead.", { columns: f.columns.join(", ") }));
    }
    if (isMy(kind) && (f.onDelete === "SET DEFAULT" || f.onUpdate === "SET DEFAULT")) problems.push(t("MySQL / MariaDB (InnoDB) don't support SET DEFAULT on relations."));
    const setNullOn = drafts.find((d) => f.columns.includes(d.name) && !d.nullable);
    if (setNullOn && (f.onDelete === "SET NULL" || f.onUpdate === "SET NULL")) problems.push(t('ON ... SET NULL needs "{name}" to accept NULL (uncheck Not null).', { name: setNullOn.name }));
  }

  if (rebuild) return { statements: [], problems, rebuild };

  for (const d of drafts) {
    if (d.orig || d.dropped || !d.name.trim()) continue;
    const fk = inline.get(d.name);
    out.push(`ALTER TABLE ${tbl} ADD COLUMN ${columnDef(kind, d)}${fk ? " " + refClause(fk) : ""}`);
  }

  // 3. New indexes, then new relations (they may use the new columns).
  for (const ix of indexes) {
    if (ix.orig || ix.dropped || !ix.columns.length) continue;
    const name = ix.name.trim() || defaultIndexName(table, ix.columns, ix.unique);
    const on = sqlite ? `${qualify(ns, name)} ON ${q(table)}` : `${q(name)} ON ${tbl}`;
    out.push(`CREATE ${ix.unique ? "UNIQUE " : ""}INDEX ${on} (${list(ix.columns)})`);
  }
  if (!sqlite) {
    for (const f of fks) {
      if (f.orig || f.dropped) continue;
      const name = f.name.trim() || defaultFkName(table, f.columns);
      out.push(`ALTER TABLE ${tbl} ADD CONSTRAINT ${q(name)} FOREIGN KEY (${list(f.columns)}) ${refClause(f)}`);
    }
  }

  return { statements: out, problems };
}

export const TYPE_SUGGESTIONS: Record<DbKind, string[]> = {
  mysql: ["int", "bigint", "tinyint(1)", "smallint", "decimal(10,2)", "float", "double", "varchar(255)", "char(36)", "text", "mediumtext", "longtext", "json", "date", "datetime", "timestamp", "time", "blob", "longblob", "enum('a','b')"],
  mariadb: ["int", "bigint", "tinyint(1)", "smallint", "decimal(10,2)", "float", "double", "varchar(255)", "char(36)", "text", "mediumtext", "longtext", "json", "date", "datetime", "timestamp", "time", "blob", "longblob", "enum('a','b')"],
  postgres: ["integer", "bigint", "smallint", "serial", "bigserial", "numeric(10,2)", "real", "double precision", "boolean", "varchar(255)", "text", "uuid", "json", "jsonb", "date", "timestamp", "timestamptz", "time", "bytea", "text[]"],
  sqlite: ["INTEGER", "REAL", "TEXT", "BLOB", "NUMERIC", "BOOLEAN", "DATETIME", "DATE"],
  // No tables on Redis.
  redis: [],
  mongo: [],
  clickhouse: [],
};

/** One column of the "New table" dialog. */
export interface NewColumn {
  key: string;
  name: string;
  type: string;
  primaryKey: boolean;
  autoIncrement: boolean;
  nullable: boolean;
  default: string;
}

export function defaultNewColumns(kind: DbKind): NewColumn[] {
  const id = kind === "sqlite" ? "INTEGER" : kind === "postgres" ? "bigint" : "bigint unsigned";
  const text = kind === "sqlite" ? "TEXT" : kind === "postgres" ? "text" : "varchar(255)";
  const ts = kind === "sqlite" ? "DATETIME" : kind === "postgres" ? "timestamptz" : "timestamp";
  return [
    { key: "c1", name: "id", type: id, primaryKey: true, autoIncrement: true, nullable: false, default: "" },
    { key: "c2", name: "name", type: text, primaryKey: false, autoIncrement: false, nullable: false, default: "" },
    { key: "c3", name: "created_at", type: ts, primaryKey: false, autoIncrement: false, nullable: false, default: "CURRENT_TIMESTAMP" },
  ];
}

export function createTableDdl(kind: DbKind, ns: string, table: string, cols: NewColumn[]): DdlPlan {
  const q = (n: string) => quoteIdent(kind, n);
  const problems: string[] = [];
  const live = cols.filter((c) => c.name.trim());
  if (!table.trim()) problems.push(t("Give the table a name."));
  if (!live.length) problems.push(t("Add at least one column."));
  const names = live.map((c) => c.name.trim());
  const dupe = names.find((n, i) => names.indexOf(n) !== i);
  if (dupe) problems.push(t('Column "{name}" appears twice.', { name: dupe }));
  const pk = live.filter((c) => c.primaryKey);
  const auto = live.filter((c) => c.autoIncrement);
  if (auto.length > 1) problems.push(t("Only one column can auto-increment."));
  if (auto.length && !auto[0].primaryKey) problems.push(t('The auto-increment column "{name}" must be the primary key.', { name: auto[0].name }));
  // SQLite only auto-increments a lone INTEGER PRIMARY KEY.
  const sqliteAuto = kind === "sqlite" && auto.length === 1 && pk.length === 1;
  if (kind === "sqlite" && auto.length && pk.length > 1) problems.push(t("SQLite can't auto-increment a composite primary key."));

  const defs = live.map((c) => {
    if (sqliteAuto && c.autoIncrement) return `  ${q(c.name.trim())} INTEGER PRIMARY KEY AUTOINCREMENT`;
    let s = `  ${q(c.name.trim())} ${c.type.trim()}`;
    if (c.autoIncrement && kind === "postgres") s += " GENERATED BY DEFAULT AS IDENTITY";
    if (!c.nullable || c.primaryKey) s += " NOT NULL";
    if (c.default.trim() && !c.autoIncrement) s += ` DEFAULT ${c.default.trim()}`;
    if (c.autoIncrement && isMy(kind)) s += " AUTO_INCREMENT";
    return s;
  });
  if (pk.length && !sqliteAuto) defs.push(`  PRIMARY KEY (${pk.map((c) => q(c.name.trim())).join(", ")})`);
  const target = ns ? `${q(ns)}.${q(table.trim())}` : q(table.trim());
  const suffix = isMy(kind) ? " ENGINE=InnoDB DEFAULT CHARSET=utf8mb4" : "";
  return { statements: problems.length ? [] : [`CREATE TABLE ${target} (\n${defs.join(",\n")}\n)${suffix}`], problems };
}
