import { invoke } from "@tauri-apps/api/core";
import type { RebuildSpec } from "./ddl";
import { translateBackend } from "./i18n";
import type { ExplainOutput } from "./plan";
import type { BoundStatement } from "./sqlParams";

export type DbKind = "sqlite" | "mysql" | "mariadb" | "postgres" | "redis" | "mongo" | "clickhouse";

/** SQL databases get the schema tree, SQL consoles, table tabs, dumps...; Redis its key browser
 *  and command console (see redis.ts), MongoDB its collections and console (see mongo.ts).
 *  ClickHouse speaks SQL but has none of these yet: its connections list their databases. */
export const isSql = (kind: DbKind | null | undefined) => kind !== "redis" && kind !== "mongo" && kind !== "clickhouse";

/** "agent": the keys of the user's SSH agent (OpenSSH agent / Pageant, SSH_AUTH_SOCK). */
export type SshAuth = { type: "password" } | { type: "key"; path: string } | { type: "agent" };

/** A host the SSH server is reached through (ProxyJump). */
export interface JumpHost {
  host: string;
  port: number;
  user: string;
  auth: SshAuth;
}

export interface SshConfig {
  host: string;
  port: number;
  user: string;
  auth: SshAuth;
  jump?: JumpHost | null;
}

export interface ConnectionConfig {
  id: string;
  name: string;
  kind: DbKind;
  host: string;
  port: number;
  user: string;
  database?: string | null;
  filePath?: string | null;
  ssh?: SshConfig | null;
  color?: string | null;
  dockerContainer?: string | null;
  /** TLS to the server; "prefer" (the default) doesn't check the certificate. */
  sslMode?: SslMode;
  /** CA certificate (PEM) to verify the server with, instead of the system roots. */
  sslCa?: string | null;
  /** Client certificate and its unencrypted private key (PEM paths, picked in a file dialog), for mutual TLS. */
  sslCert?: string | null;
  sslKey?: string | null;
  /** Folder (project) the connection is filed under; null = top level. */
  folder?: string | null;
  /** MongoDB: a mongodb:// or mongodb+srv:// URI used instead of host and port (never with a password). */
  uri?: string | null;
  /** MongoDB: the database the user is defined in (authSource); "admin" when empty. */
  authSource?: string | null;
  /** SQLite only: `filePath` is on the SSH server (`ssh`), opened with the server's sqlite3. */
  sqliteSsh?: SqliteSsh | null;
}

export interface SqliteSsh {
  /** sqlite3 binary on the server (default: `sqlite3` from the PATH). */
  binary?: string | null;
  /** Create the file on the next connection if it doesn't exist (cleared once created). */
  create: boolean;
}

export type SslMode = "disable" | "prefer" | "require" | "verify-ca" | "verify-full";

export interface FileFilter {
  name: string;
  extensions: string[];
}

/** `undefined` keeps the stored secret, `""` clears it. */
export interface Secrets {
  password?: string;
  sshSecret?: string;
  /** Password or key passphrase of the jump host. */
  jumpSecret?: string;
}

export interface ConnectInfo {
  version: string;
  namespaces: string[];
  tunnelPort: number | null;
}

export interface TableInfo {
  name: string;
  kind: "table" | "view";
}

export interface ColumnInfo {
  name: string;
  dataType: string;
  nullable: boolean;
  primaryKey: boolean;
  default: string | null;
  /** MySQL EXTRA (auto_increment, on update ...), "identity" on Postgres. */
  extra: string | null;
}

export interface ForeignKey {
  name: string;
  namespace: string;
  table: string;
  columns: string[];
  refNamespace: string;
  refTable: string;
  /** Empty entries (SQLite) mean "the referenced table's primary key". */
  refColumns: string[];
  onUpdate: string;
  onDelete: string;
}

export interface IndexInfo {
  name: string;
  columns: string[];
  unique: boolean;
  primary: boolean;
}

export interface TableMeta {
  foreignKeys: ForeignKey[];
  /** Foreign keys of other tables pointing at this one. */
  referencedBy: ForeignKey[];
  indexes: IndexInfo[];
}

export type Cell = string | number | boolean | null;

export interface StatementResult {
  columns: { name: string; typeName: string }[];
  rows: Cell[][];
  rowsAffected: number;
  truncated: boolean;
  elapsedMs: number;
  /** The console query paused on this result (row cap reached): more rows can be fetched with it. */
  cursor?: number | null;
  /** The table the result can be edited in (from the driver's column metadata). */
  source?: ResultSource | null;
  /** Why it can't be (results with columns only). */
  readOnly?: SourceReadOnly | null;
}

/** The single base table a console result comes from. */
export interface ResultSource {
  namespace: string;
  table: string;
  /** For each result column, the table column it shows; null for computed columns. */
  columns: (string | null)[];
  /** Columns identifying a row: the primary key, or a unique key on NOT NULL columns. */
  key: string[];
}

export type SourceReadOnly = "computed" | "severalTables" | "view" | "temporary" | "unknownTable" | "noKey" | "keyMissing";

/** The next rows of a paused console result. */
export interface ResultPage {
  rows: Cell[][];
  /** More rows remain; otherwise the result is complete (and released by the backend). */
  more: boolean;
  /** Results of the statements after the paged one, run once its rows were all read. */
  rest: StatementResult[];
  error: string | null;
}

export interface ScriptResult {
  results: StatementResult[];
  error: string | null;
  elapsedMs: number;
  /** The console session's transaction after the run (null: unknown). */
  tx?: { open: boolean; aborted: boolean } | null;
}

export interface TableQuery {
  namespace: string;
  table: string;
  filter: string | null;
  orderBy: { column: string; desc: boolean } | null;
  limit: number;
  offset: number;
}

export interface TablePage {
  result: StatementResult;
  total: number | null;
}

export interface KeyValue {
  column: string;
  value: string | null;
}

export interface CellEdit {
  key: KeyValue[];
  column: string;
  value: string | null;
}

export interface TableChanges {
  updates: CellEdit[];
  /** Primary key values of each row to delete. */
  deletes: KeyValue[][];
  /** Explicitly set columns of each new row; the others get their DEFAULT. */
  inserts: KeyValue[][];
}

export interface GraphColumn {
  name: string;
  dataType: string;
  nullable: boolean;
  primaryKey: boolean;
}

export interface GraphTable {
  name: string;
  kind: string;
  columns: GraphColumn[];
}

export interface SchemaGraph {
  tables: GraphTable[];
  foreignKeys: ForeignKey[];
}

export interface SnapshotIndex {
  name: string;
  /** "(expression)" for an expression part. */
  columns: string[];
  unique: boolean;
  primary: boolean;
  /** Backs a constraint (Postgres UNIQUE / PRIMARY KEY, SQLite UNIQUE in the table definition). */
  constraint: boolean;
  /** pg_get_indexdef on Postgres, the stored sql on SQLite. */
  definition: string | null;
}

export interface SnapshotTable {
  name: string;
  kind: "table" | "view";
  columns: ColumnInfo[];
  foreignKeys: ForeignKey[];
  indexes: SnapshotIndex[];
  /** Definitions are `CHECK (...)`. */
  checks: { name: string; definition: string }[];
  /** View: its query (its CREATE VIEW on SQLite). SQLite table: its CREATE TABLE. */
  definition: string | null;
}

/** The whole structure of a schema, for the schema comparison. */
export interface SchemaSnapshot {
  tables: SnapshotTable[];
}

export interface CsvPreview {
  delimiter: string;
  rows: string[][];
}

export interface CsvImport {
  namespace: string;
  table: string;
  path: string;
  delimiter: string;
  header: boolean;
  /** Target column for each CSV column (null = skip). */
  mapping: (string | null)[];
  emptyAsNull: boolean;
}

/** A SQLite table rebuild: the whole script (pragmas and transaction included) and what it leaves out. */
export interface RebuildPlan {
  script: string[];
  warnings: string[];
}

export interface DockerCandidate {
  containerId: string;
  name: string;
  image: string;
  kind: DbKind;
  hostPort: number | null;
  user: string;
  password: string | null;
  database: string | null;
  status: string;
}

/** Data compare (backend: db/datacmp.rs). */
export interface DataCompareRequest {
  /** Chosen by the caller: follows the progress, cancels, and builds the sync script. */
  job: number;
  source: { namespace: string; table: string };
  target: { namespace: string; table: string };
  key: string[];
  exclude: string[];
  /** Differing rows kept per category (default 10,000). */
  cap?: number;
}

export interface DataCompareResult {
  key: string[];
  /** Compared columns after the key; rows hold `key` + `columns` values. */
  columns: string[];
  excluded: string[];
  onlySourceColumns: string[];
  onlyTargetColumns: string[];
  sourceRows: number;
  targetRows: number;
  counts: { identical: number; different: number; onlySource: number; onlyTarget: number };
  different: { source: Cell[]; target: Cell[]; changed: number[] }[];
  onlySource: Cell[][];
  onlyTarget: Cell[][];
  /** Every differing row was kept: the script can be built and applied from them. */
  complete: boolean;
  elapsedMs: number;
}

export interface SyncOptions {
  insert: boolean;
  update: boolean;
  delete: boolean;
}

export const api = {
  listConnections: () => invoke<ConnectionConfig[]>("list_connections"),
  saveConnection: (config: ConnectionConfig, secrets: Secrets) =>
    invoke<ConnectionConfig>("save_connection", { config, secrets }),
  deleteConnection: (id: string) => invoke<void>("delete_connection", { id }),
  listFolders: () => invoke<string[]>("list_folders"),
  addFolder: (name: string) => invoke<string>("add_folder", { name }),
  renameFolder: (from: string, to: string) => invoke<string>("rename_folder", { from, to }),
  deleteFolder: (name: string) => invoke<void>("delete_folder", { name }),
  moveConnection: (id: string, folder: string | null) => invoke<ConnectionConfig>("move_connection", { id, folder }),
  testConnection: (config: ConnectionConfig, secrets: Secrets) =>
    invoke<string>("test_connection", { config, secrets }),
  connect: (id: string) => invoke<ConnectInfo>("connect", { id }),
  disconnect: (id: string) => invoke<void>("disconnect", { id }),
  listNamespaces: (id: string) => invoke<string[]>("list_namespaces", { id }),
  listTables: (id: string, namespace: string) => invoke<TableInfo[]>("list_tables", { id, namespace }),
  listColumns: (id: string, namespace: string, table: string) =>
    invoke<ColumnInfo[]>("list_columns", { id, namespace, table }),
  cancelQuery: (id: string) => invoke<void>("cancel_query", { id }),
  /** `manual`: the console's Manual transaction mode (see transactions.ts). `bound`: the statements
   *  with their query parameters (see sqlParams.ts), run one by one. */
  execute: (id: string, sql: string, namespace: string | null, manual = false, bound?: BoundStatement[]) =>
    invoke<ScriptResult>("execute", { id, sql, namespace, manual, bound: bound ?? null }),
  /** The execution plan of one statement, run on the console's connection (`analyze`: EXPLAIN ANALYZE). */
  explain: (id: string, sql: string, namespace: string | null, analyze: boolean, bound?: BoundStatement) =>
    invoke<ExplainOutput>("explain", { id, sql, namespace, analyze, bound: bound ?? null }),
  fetchRows: (id: string, cursor: number, max: number) => invoke<ResultPage>("fetch_rows", { id, cursor, max }),
  releaseRows: (id: string, cursor: number) => invoke<void>("release_rows", { id, cursor }),
  fetchTable: (id: string, query: TableQuery) => invoke<TablePage>("fetch_table", { id, query }),
  applyChanges: (id: string, namespace: string, table: string, changes: TableChanges) =>
    invoke<number>("apply_changes", { id, namespace, table, changes }),
  schemaGraph: (id: string, namespace: string) => invoke<SchemaGraph>("schema_graph", { id, namespace }),
  schemaSnapshot: (id: string, namespace: string) => invoke<SchemaSnapshot>("schema_snapshot", { id, namespace }),
  tableMeta: (id: string, namespace: string, table: string) => invoke<TableMeta>("table_meta", { id, namespace, table }),
  runDdl: (id: string, statements: string[]) => invoke<void>("run_ddl", { id, statements }),
  /** SQLite table rebuild: the script it would run (apply = false), or runs it and returns it. */
  sqliteRebuild: (id: string, namespace: string, table: string, spec: RebuildSpec, apply: boolean) =>
    invoke<RebuildPlan>("sqlite_rebuild", { id, namespace, table, spec, apply }),
  /** Creation SQL of a table or view (SHOW CREATE / sqlite_master / rebuilt from the Postgres catalogs). */
  tableDdl: (id: string, namespace: string, table: string) => invoke<string>("table_ddl", { id, namespace, table }),
  exportTable: (
    id: string,
    request: { namespace: string; table: string; filter: string | null; format: "csv" | "json" | "sql" | "xlsx"; path: string; safeCsv?: boolean },
  ) => invoke<number>("export_table", { id, request }),
  dumpSchema: (id: string, namespace: string, path: string, includeData: boolean) =>
    invoke<number>("dump_schema", { id, namespace, path, includeData }),
  previewCsv: (path: string, delimiter: string | null) => invoke<CsvPreview>("preview_csv", { path, delimiter }),
  importCsv: (id: string, request: CsvImport) => invoke<number>("import_csv", { id, request }),
  readTextFile: (path: string) => invoke<string>("read_text_file", { path }),
  saveTextFile: (path: string, contents: string) => invoke<void>("save_text_file", { path, contents }),
  /** A result in memory as an Excel workbook (numbers as numbers, bold header). */
  saveXlsx: (path: string, columns: { name: string; typeName: string }[], rows: Cell[][]) => invoke<void>("save_xlsx", { path, columns, rows }),
  dockerDiscover: () => invoke<DockerCandidate[]>("docker_discover"),
  /** Native open / save dialog, run by the backend: only paths chosen there can be read or written. */
  pickFile: (request: { save: boolean; title?: string; defaultName?: string; filters?: FileFilter[] }) =>
    invoke<string | null>("pick_file", { request }),
  dataCompare: (sourceId: string, targetId: string, request: DataCompareRequest) =>
    invoke<DataCompareResult>("data_compare", { sourceId, targetId, request }),
  dataCompareProgress: (job: number) => invoke<{ sourceRows: number; targetRows: number } | null>("data_compare_progress", { job }),
  dataCompareCancel: (job: number) => invoke<void>("data_compare_cancel", { job }),
  dataCompareRelease: (jobs: number[]) => invoke<void>("data_compare_release", { jobs }),
  dataCompareScript: (jobs: number[], options: SyncOptions, header: string[]) =>
    invoke<{ sql: string; statements: number }>("data_compare_script", { jobs, options, header }),
  dataCompareApply: (targetId: string, jobs: number[], options: SyncOptions) =>
    invoke<number>("data_compare_apply", { targetId, jobs, options }),
  /** The full script to a file (the tables compared again), when not every differing row was kept. */
  dataCompareSave: (jobs: number[], options: SyncOptions, header: string[], path: string) =>
    invoke<number>("data_compare_save", { jobs, options, header, path }),
};

export const KIND_LABEL: Record<DbKind, string> = {
  sqlite: "SQLite",
  mysql: "MySQL",
  mariadb: "MariaDB",
  postgres: "PostgreSQL",
  redis: "Redis",
  mongo: "MongoDB",
  clickhouse: "ClickHouse",
};

export const DEFAULT_PORT: Record<DbKind, number> = {
  sqlite: 0,
  mysql: 3306,
  mariadb: 3306,
  postgres: 5432,
  redis: 6379,
  mongo: 27017,
  // The HTTP port; HTTPS is 8443 (the connection dialog switches with TLS).
  clickhouse: 8123,
};

export function quoteIdent(kind: DbKind, name: string): string {
  if (kind === "mysql" || kind === "mariadb") return "`" + name.replace(/`/g, "``") + "`";
  return '"' + name.replace(/"/g, '""') + '"';
}

/** SQL string literal. MySQL / MariaDB also treat backslash as an escape character
 *  (unless NO_BACKSLASH_ESCAPES), so it's doubled there or a value could end the string. */
export function sqlString(kind: DbKind, v: string): string {
  let s = v.replace(/'/g, "''");
  if (kind === "mysql" || kind === "mariadb") s = s.replace(/\\/g, "\\\\");
  return `'${s}'`;
}

export function errorMessage(e: unknown): string {
  return translateBackend(typeof e === "string" ? e : e instanceof Error ? e.message : JSON.stringify(e));
}
