// In-memory fake backend so the UI can be worked on in a plain browser
// (`npm run dev`, outside Tauri). Never bundled into the app: main.tsx only
// imports it in dev mode when the Tauri runtime is absent.

import pgPlanSample from "../fixtures/explain/pg-plain.json?raw";
import pgAnalyzeSample from "../fixtures/explain/pg-analyze-nested.json?raw";
import { redisHandlers } from "./redisMock";
import { mongoDatabases, mongoHandlers } from "./mongoMock";
import { dataCompareHandlers } from "./dataCompareMock";

type Row = (string | number | null)[];
type Col = { name: string; typeName: string; dataType: string; primaryKey: boolean; extra: string | null };

const col = (name: string, type: string, primaryKey = false, extra: string | null = null): Col => ({ name, typeName: type, dataType: type, primaryKey, extra });

const FIRST = ["Alice", "Bruno", "Chloé", "David", "Emma", "Farid", "Grace", "Hugo", "Inès", "Jonas", "Karim", "Léa", "Marco", "Nina", "Oscar", "Paula", "Quentin", "Rosa", "Sami", "Tara"];
const LAST = ["Martin", "Nguyen", "Garcia", "Schmidt", "Rossi", "Dubois", "Kowalski", "Silva", "Novak", "Moreau", "Jensen", "Haddad", "Laurent", "Okafor"];
const person = (i: number) => [FIRST[i % FIRST.length], LAST[(i * 5 + Math.floor(i / 20)) % LAST.length]] as const;
const pad = (n: number) => String(n).padStart(2, "0");
const preferences = (i: number) =>
  JSON.stringify({ theme: i % 3 ? "dark" : "light", newsletter: i % 2 === 0, language: ["en", "fr", "de", "es"][i % 4], tags: i % 5 ? ["vip"] : [] });

const PRODUCTS: [string, number][] = [
  ["Mechanical keyboard", 129.0], ["Wireless mouse", 49.9], ["27\" monitor", 329.0], ["USB-C hub", 39.5], ["Laptop stand", 59.0],
  ["Noise-cancelling headphones", 249.0], ["Webcam 4K", 119.0], ["Desk lamp", 34.9], ["Ergonomic chair", 489.0], ["Standing desk", 699.0],
  ["Cable kit", 19.9], ["External SSD 1 TB", 109.0],
];
const STATUS = ["paid", "shipped", "delivered", "delivered", "cancelled", "pending"];

// A small shop: the demo data of `npm run dev` (and of the README screenshots).
const tables: Record<string, { columns: Col[]; rows: Row[] }> = {
  users: {
    columns: [
      col("id", "INTEGER", true, "auto_increment"),
      col("email", "TEXT"),
      col("name", "TEXT"),
      col("score", "REAL"),
      col("created_at", "DATETIME"),
      col("birthday", "DATE"),
      col("preferences", "JSON"),
    ],
    rows: Array.from({ length: 1234 }, (_, i) => {
      const [first, last] = person(i);
      return [
        i + 1,
        `${first.toLowerCase().normalize("NFD").replace(/\p{M}/gu, "")}.${last.toLowerCase()}${i >= 20 ? i : ""}@example.com`,
        `${first} ${last}`,
        i % 7 ? Math.round(((i * 37) % 1000) * 1.3) / 10 : null,
        `2024-${pad((i % 12) + 1)}-${pad((i % 28) + 1)} ${pad(8 + (i % 12))}:${pad((i * 7) % 60)}:${pad((i * 13) % 60)}`,
        i % 3 ? `19${70 + (i % 30)}-${pad((i % 12) + 1)}-${pad(((i * 3) % 28) + 1)}` : null,
        i % 4 ? preferences(i) : null,
      ];
    }),
  },
  products: {
    columns: [col("id", "INTEGER", true, "auto_increment"), col("name", "TEXT"), col("price", "DECIMAL(10,2)"), col("stock", "INTEGER")],
    rows: PRODUCTS.map(([name, price], i) => [i + 1, name, price, (i * 17) % 90]),
  },
  orders: {
    columns: [col("id", "INTEGER", true, "auto_increment"), col("user_id", "INTEGER"), col("status", "TEXT"), col("total", "DECIMAL(10,2)"), col("created_at", "DATETIME")],
    rows: Array.from({ length: 480 }, (_, i) => [
      i + 1,
      ((i * 13) % 200) + 1,
      STATUS[i % STATUS.length],
      Math.round(((i * 97) % 900) * 100 + 1990) / 100,
      `2024-${pad((i % 12) + 1)}-${pad((i % 28) + 1)} ${pad(9 + (i % 10))}:${pad((i * 11) % 60)}:00`,
    ]),
  },
  order_items: {
    columns: [col("id", "INTEGER", true, "auto_increment"), col("order_id", "INTEGER"), col("product_id", "INTEGER"), col("quantity", "INTEGER"), col("unit_price", "DECIMAL(10,2)")],
    rows: Array.from({ length: 1100 }, (_, i) => {
      const p = (i * 5) % PRODUCTS.length;
      return [i + 1, (i % 480) + 1, p + 1, (i % 3) + 1, PRODUCTS[p][1]];
    }),
  },
  logs: {
    columns: [col("id", "INTEGER", true, "auto_increment"), col("user_id", "INTEGER"), col("action", "TEXT"), col("at", "DATETIME")],
    rows: Array.from({ length: 300 }, (_, i) => [i + 1, (i % 40) + 1, ["login", "logout", "buy", "sell"][i % 4], `2024-05-0${(i % 9) + 1} 12:00:00`]),
  },
};

const fk = (table: string, column: string, refTable: string, onDelete = "CASCADE") => ({
  name: `fk_${table}_${column}`,
  namespace: "main",
  table,
  columns: [column],
  refNamespace: "main",
  refTable,
  refColumns: ["id"],
  onUpdate: "NO ACTION",
  onDelete,
});
const foreignKeys = [fk("logs", "user_id", "users"), fk("orders", "user_id", "users", "RESTRICT"), fk("order_items", "order_id", "orders"), fk("order_items", "product_id", "products", "RESTRICT")];

let cancelSlow: (() => void) | null = null;

const connection = { id: "demo", name: "Demo SQLite", kind: "sqlite", host: "", port: 0, user: "", filePath: "demo.db", color: "#F97316", folder: "Shop" as string | null };
let connections: (typeof connection)[] = [
  connection,
  { ...connection, id: "demo-admin", name: "Demo SQLite (admin)", color: "#EF4444" },
  { ...connection, id: "scratch", name: "Scratch", color: "#22C55E", folder: null },
  // A SQLite file on a server, opened with its sqlite3 over SSH (answered like the demo file).
  {
    ...connection,
    id: "laravel-dev",
    name: "Laravel (dev server)",
    filePath: "~/app/database/database.sqlite",
    color: "#06B6D4",
    ssh: { host: "dev.example.com", port: 22, user: "deploy", auth: { type: "agent" } },
    sqliteSsh: { binary: null, create: false },
  } as typeof connection,
  // Only shown in the tree (the mock answers every connection like SQLite).
  { ...connection, id: "pg-prod", name: "Billing (production)", kind: "postgres", host: "db.internal", port: 5432, user: "app", filePath: "", color: "#3B82F6", folder: "Billing" },
  { ...connection, id: "maria-stats", name: "Analytics", kind: "mariadb", host: "127.0.0.1", port: 3306, user: "stats", filePath: "", color: "#A855F7", folder: "Billing" },
  { ...connection, id: "mysql-legacy", name: "Legacy CRM", kind: "mysql", host: "127.0.0.1", port: 3307, user: "crm", filePath: "", color: "#EAB308", folder: "Billing" },
  // Answered by redisMock.ts.
  { ...connection, id: "redis-cache", name: "Cache & queues", kind: "redis", host: "127.0.0.1", port: 6379, user: "", filePath: "", color: "#06B6D4", folder: "Shop" },
  // Answered by mongoMock.ts.
  { ...connection, id: "mongo-shop", name: "Shop documents", kind: "mongo", host: "127.0.0.1", port: 27017, user: "", filePath: "", color: "#22C55E", folder: "Shop" },
  // Connects and lists its databases.
  { ...connection, id: "clickhouse-events", name: "Events", kind: "clickhouse", host: "127.0.0.1", port: 8123, user: "default", filePath: "", color: "#6366F1", folder: "Billing" },
];
let folders = ["Shop", "Billing", "Empty project"];

/** Understands the `"col" = value` filters produced by relation navigation. */
function applyFilter(t: { columns: Col[]; rows: Row[] }, filter: string | null): Row[] {
  const m = filter && /^"?(\w+)"?\s*=\s*'?(.*?)'?$/.exec(filter.trim());
  if (!m) return [...t.rows];
  const i = t.columns.findIndex((c) => c.name === m[1]);
  return t.rows.filter((r) => String(r[i]) === m[2]);
}

const handlers: Record<string, (a: any) => unknown> = {
  list_connections: () => connections,
  save_connection: ({ config }) => {
    const c = { ...config, id: config.id || `c${connections.length}`, folder: config.folder?.trim() || null };
    const i = connections.findIndex((x) => x.id === c.id);
    if (i >= 0) connections[i] = c;
    else connections.push(c);
    if (c.folder && !folders.includes(c.folder)) folders.push(c.folder);
    return c;
  },
  delete_connection: ({ id }) => {
    connections = connections.filter((c) => c.id !== id);
  },
  list_folders: () => folders,
  add_folder: ({ name }) => {
    if (!folders.includes(name.trim())) folders.push(name.trim());
    return name.trim();
  },
  rename_folder: ({ from, to }) => {
    folders = [...new Set(folders.map((f) => (f === from ? to : f)))];
    connections.forEach((c) => c.folder === from && (c.folder = to));
    return to;
  },
  delete_folder: ({ name }) => {
    folders = folders.filter((f) => f !== name);
    connections.forEach((c) => c.folder === name && (c.folder = null));
  },
  move_connection: ({ id, folder }) => {
    const c = connections.find((x) => x.id === id)!;
    c.folder = folder;
    if (folder && !folders.includes(folder)) folders.push(folder);
    return c;
  },
  connect: ({ id }) => {
    const kind = connections.find((c) => c.id === id)?.kind;
    if (kind === "redis") return { version: "Redis 7.4.1 (mock)", namespaces: Array.from({ length: 16 }, (_, i) => String(i)), tunnelPort: null };
    if (kind === "mongo") return { version: "MongoDB 8.0.4 (mock)", namespaces: mongoDatabases(), tunnelPort: null };
    if (kind === "clickhouse")
      return { version: "ClickHouse 25.8.3.66 (mock)", namespaces: ["INFORMATION_SCHEMA", "analytics", "default", "information_schema", "system"], tunnelPort: null };
    return { version: "SQLite 3.46 (mock)", namespaces: ["main"], tunnelPort: null };
  },
  list_namespaces: () => ["main"],
  list_tables: () => Object.keys(tables).map((name) => ({ name, kind: "table" })),
  list_columns: ({ table }) =>
    tables[table].columns.map((c) => ({ name: c.name, dataType: c.dataType, nullable: !c.primaryKey, primaryKey: c.primaryKey, default: null, extra: c.extra })),
  schema_graph: () => ({
    tables: Object.entries(tables).map(([name, t]) => ({
      name,
      kind: "table",
      columns: t.columns.map((c) => ({ name: c.name, dataType: c.dataType, nullable: !c.primaryKey, primaryKey: c.primaryKey })),
    })),
    foreignKeys,
  }),
  table_meta: ({ table }) => ({
    foreignKeys: foreignKeys.filter((f) => f.table === table),
    referencedBy: foreignKeys.filter((f) => f.refTable === table),
    indexes: [{ name: `pk_${table}`, columns: ["id"], unique: true, primary: true }],
  }),
  // "Demo SQLite" is the up-to-date schema; the other connections are a slightly older copy of it.
  schema_snapshot: ({ id }) => {
    const pk = { name: "PRIMARY", columns: ["id"], unique: true, primary: true, constraint: true, definition: null };
    const snapshot = Object.entries(tables).map(([name, t]) => ({
      name,
      kind: "table",
      columns: t.columns.map((c) => ({ name: c.name, dataType: c.dataType, nullable: !c.primaryKey, primaryKey: c.primaryKey, default: null, extra: null })),
      foreignKeys: foreignKeys.filter((f) => f.table === name),
      indexes: [pk, ...(name === "logs" ? [{ name: "idx_logs_at", columns: ["at"], unique: false, primary: false, constraint: false, definition: "CREATE INDEX idx_logs_at ON logs (at)" }] : [])],
      checks: [],
      definition: (handlers.table_ddl({ table: name }) as string).trim().replace(/;$/, ""),
    }));
    if (id === "demo") {
      snapshot.push({ ...snapshot[0], name: "active_users", kind: "view", columns: [], foreignKeys: [], indexes: [], definition: "CREATE VIEW active_users AS SELECT * FROM users WHERE score > 0" });
      return { tables: snapshot };
    }
    const users = snapshot.find((t) => t.name === "users")!;
    users.columns = users.columns.filter((c) => c.name !== "preferences").map((c) => (c.name === "score" ? { ...c, dataType: "TEXT" } : c));
    users.columns.push({ name: "legacy_code", dataType: "TEXT", nullable: true, primaryKey: false, default: null, extra: null });
    const logs = snapshot.find((t) => t.name === "logs")!;
    logs.foreignKeys = [];
    logs.indexes = [pk];
    snapshot.push({ ...logs, name: "old_sessions", columns: logs.columns.slice(0, 2), definition: 'CREATE TABLE "old_sessions" (id INTEGER PRIMARY KEY, user_id INTEGER)' });
    return { tables: snapshot };
  },
  table_ddl: ({ table }) => {
    const t = tables[table];
    if (!t) throw "No such table or view";
    const cols = t.columns.map((c) => `  "${c.name}" ${c.dataType}${c.primaryKey ? " PRIMARY KEY" : ""}`);
    for (const f of foreignKeys.filter((f) => f.table === table)) cols.push(`  FOREIGN KEY ("${f.columns[0]}") REFERENCES "${f.refTable}" ("id") ON DELETE ${f.onDelete}`);
    return `CREATE TABLE "${table}" (\n${cols.join(",\n")}\n);\n`;
  },
  run_ddl: ({ statements }) => {
    console.info("[mock] DDL", statements);
    for (const sql of statements as string[]) {
      const name = (re: RegExp) => re.exec(sql)?.[1];
      const created = name(/^CREATE TABLE "main"\."(\w+)"/);
      if (created) tables[created] = { columns: [col("id", "INTEGER", true, "auto_increment"), col("name", "TEXT")], rows: [] };
      const dropped = name(/^DROP TABLE "main"\."(\w+)"/);
      if (dropped) delete tables[dropped];
      const renamed = /^ALTER TABLE "main"\."(\w+)" RENAME TO "(\w+)"/.exec(sql);
      if (renamed) {
        tables[renamed[2]] = tables[renamed[1]];
        delete tables[renamed[1]];
      }
    }
  },
  // The real plan comes from the stored CREATE TABLE; the mock only shows its shape and changes nothing.
  sqlite_rebuild: ({ table, spec, apply }) => {
    if (apply) console.info("[mock] rebuild", table, spec);
    const tmp = `"main"."_rustgrip_new_${table}"`;
    return {
      script: [
        "PRAGMA foreign_keys = OFF",
        "PRAGMA legacy_alter_table = ON",
        "BEGIN",
        `CREATE TABLE ${tmp} (...)`,
        `INSERT INTO ${tmp} (...) SELECT ... FROM "main"."${table}"`,
        `DROP TABLE "main"."${table}"`,
        `ALTER TABLE ${tmp} RENAME TO "${table}"`,
        `PRAGMA "main".foreign_key_check("${table}")`,
        "COMMIT",
        "PRAGMA legacy_alter_table = OFF",
        "PRAGMA foreign_keys = ON",
      ],
      warnings: [],
    };
  },
  fetch_table: ({ query }) => {
    const t = tables[query.table];
    const r = applyFilter(t, query.filter);
    if (query.orderBy) {
      const i = t.columns.findIndex((c) => c.name === query.orderBy.column);
      r.sort((a, b) => ((a[i] ?? -Infinity) > (b[i] ?? -Infinity) ? 1 : -1) * (query.orderBy.desc ? -1 : 1));
    }
    return {
      result: { columns: t.columns, rows: r.slice(query.offset, query.offset + query.limit), rowsAffected: 0, truncated: false, elapsedMs: 1.2 },
      total: r.length,
    };
  },
  apply_changes: ({ table, changes }) => {
    const t = tables[table];
    const find = (key: any[]) => {
      const row = t.rows.find((r) => String(r[0]) === key[0].value);
      if (!row) throw "A row update matched 0 rows instead of 1. Nothing was saved.";
      return row;
    };
    for (const e of changes.updates) find(e.key)[t.columns.findIndex((c) => c.name === e.column)] = e.value;
    for (const k of changes.deletes) t.rows.splice(t.rows.indexOf(find(k)), 1);
    for (const values of changes.inserts) {
      const row: Row = t.columns.map(() => null);
      row[0] = Math.max(0, ...t.rows.map((r) => Number(r[0]))) + 1;
      for (const v of values) row[t.columns.findIndex((c) => c.name === v.column)] = v.value;
      t.rows.push(row);
    }
    return changes.updates.length + changes.deletes.length + changes.inserts.length;
  },
  cancel_query: () => {
    cancelSlow?.();
  },
  // Transactions (src/transactions.ts): BEGIN / COMMIT / ROLLBACK typed by hand, Manual mode,
  // and "fail" in a script aborts a transaction on the Postgres demo connection.
  tx_state: ({ id }) => mockTx[id] ?? CLOSED_TX,
  end_transaction: ({ id, commit }) => {
    const was = mockTx[id];
    mockTx[id] = CLOSED_TX;
    if (commit && was?.aborted) throw "The transaction had failed (an error aborted it), so it was rolled back: nothing was committed";
    return CLOSED_TX;
  },
  apply_console_changes: (args) => {
    mockTx[args.id] = { open: true, aborted: false };
    return handlers.apply_changes(args);
  },
  // Any script containing SLEEP runs until it's cancelled (or 30 s), to try the Stop button.
  execute: async (args) => {
    const out = (await handlers.runScript(args)) as { error: string | null };
    return { ...out, tx: mockTxAfter(args.id, args.sql, !!args.manual, !!out.error) };
  },
  runScript: async ({ sql }) => {
    if (/sleep/i.test(sql)) {
      const cancelled = await new Promise<boolean>((resolve) => {
        const t = setTimeout(() => resolve(false), 30000);
        cancelSlow = () => {
          clearTimeout(t);
          resolve(true);
        };
      });
      if (cancelled) return { results: [], error: "Query execution was interrupted", elapsedMs: 0 };
    }
    // "many_rows" stands for a large result: 10 000 rows first, then pages up to 25 000.
    if (/many_rows/i.test(sql)) {
      mockCursor = { id: (mockCursor?.id ?? 0) + 1, next: 10_000 };
      const result = { columns: [{ name: "n", typeName: "INTEGER" }], rows: manyRows(0, 10_000), rowsAffected: 0, truncated: false, elapsedMs: 3.1, readOnly: "computed" };
      return { results: [{ ...result, cursor: mockCursor.id }], error: null, elapsedMs: 3.1 };
    }
    mockCursor = null;
    return handlers.executeResult(null);
  },
  // The demo SQLite file's plan; "Billing (production)" answers with a captured Postgres plan.
  explain: ({ id, sql, analyze }) => {
    const stmt = sql.trim().replace(/;+$/, "").trim();
    if (!stmt) throw "Nothing to explain: put the cursor on a statement";
    if (stmt.includes(";")) throw "Explain works on one statement: put the cursor on it or select only that statement";
    if (id === "pg-prod") {
      const prefix = analyze ? "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)" : "EXPLAIN (FORMAT JSON)";
      return { format: "postgres-json", analyzed: analyze, query: `${prefix} ${stmt}`, raw: analyze ? pgAnalyzeSample : pgPlanSample, elapsedMs: 12.4, rolledBack: analyze };
    }
    if (analyze) throw "SQLite has no EXPLAIN ANALYZE: use Explain without Analyze";
    const table = /\bfrom\s+"?(\w+)/i.exec(stmt)?.[1] ?? "users";
    if (!tables[table]) throw `no such table: ${table}`;
    const rows = [
      [3, 0, 216, `SCAN ${table}`],
      [8, 0, 45, "SEARCH o USING INDEX orders_user_id (user_id=?)"],
      [21, 0, 0, "SCALAR SUBQUERY 1"],
      [26, 21, 216, "SCAN order_items"],
      [40, 0, 0, "USE TEMP B-TREE FOR ORDER BY"],
    ];
    const raw = ["id\tparent\tnotused\tdetail", ...rows.map((r) => r.join("\t"))].join("\n");
    return { format: "sqlite", analyzed: false, query: `EXPLAIN QUERY PLAN ${stmt}`, raw, elapsedMs: 0.4, rolledBack: false };
  },
  fetch_rows: ({ cursor, max }) => {
    const open = mockCursor;
    if (!open || open.id !== cursor) throw "This result is no longer open: run the query again to get more rows";
    const end = Math.min(MANY_ROWS, open.next + max);
    const rows = manyRows(open.next, end);
    open.next = end;
    const more = end < MANY_ROWS;
    if (!more) mockCursor = null;
    return { rows, more, rest: [], error: null };
  },
  release_rows: ({ cursor }) => {
    if (mockCursor?.id === cursor) mockCursor = null;
  },
  // Editable in place: the columns come from "users", with its primary key.
  executeResult: () => ({
    results: [
      {
        columns: tables.users.columns,
        rows: tables.users.rows.slice(0, 50),
        rowsAffected: 0,
        truncated: false,
        elapsedMs: 0.8,
        source: { namespace: "main", table: "users", columns: tables.users.columns.map((c) => c.name), key: ["id"] },
      },
    ],
    error: null,
    elapsedMs: 0.8,
  }),
  docker_discover: () => [],
  // The browser build keeps its state in its own storage only.
  load_ui_state: () => null,
  save_ui_state: () => {},
  export_table: ({ request }) => {
    console.info("[mock] export", request);
    return tables[request.table].rows.length;
  },
  dump_schema: ({ namespace }) => {
    console.info("[mock] dump", namespace);
    return Object.values(tables).reduce((n, t) => n + t.rows.length, 0);
  },
  preview_csv: ({ delimiter }) => ({
    delimiter: delimiter ?? ",",
    rows: [["email", "name", "score"], ["new1@example.com", "New One", "1.5"], ["new2@example.com", "New Two", ""]],
  }),
  import_csv: ({ request }) => {
    const t = tables[request.table];
    t.rows.push([Math.max(...t.rows.map((r) => Number(r[0]))) + 1, "new1@example.com", "New One", 1.5, null, null, null]);
    return 2;
  },
  read_text_file: () => "-- opened from a file\nSELECT 1;",
  save_text_file: ({ path }) => console.info("[mock] save", path),
  save_xlsx: ({ path, rows }) => console.info("[mock] save xlsx", path, rows.length),
  ...redisHandlers,
  ...mongoHandlers,
  // The interface size (appearance.ts): the CSS zoom stands for the WebView zoom.
  "plugin:webview|set_webview_zoom": ({ value }) => {
    document.documentElement.style.zoom = value === 1 ? "" : String(value);
  },
  ...dataCompareHandlers(tables),
  pick_file: ({ request }) => (request.save ? `C:/Users/demo/${request.defaultName ?? "export.csv"}` : "C:/Users/demo/data.csv"),
};

const CLOSED_TX = { open: false, aborted: false };
const mockTx: Record<string, { open: boolean; aborted: boolean }> = {};
function mockTxAfter(id: string, sql: string, manual: boolean, failed: boolean) {
  const last = sql.trim().split(/;\s*/).filter(Boolean).at(-1) ?? "";
  const was = mockTx[id] ?? CLOSED_TX;
  let next = was;
  if (/^(commit|rollback|end)\b/i.test(last)) next = CLOSED_TX;
  else if (/^(begin|start transaction)\b/i.test(last) || manual) next = { open: true, aborted: false };
  if (/\bfail\b/i.test(sql) && id === "pg-prod" && next.open) next = { open: true, aborted: true };
  else if (was.aborted && next.open) next = was;
  mockTx[id] = next;
  return failed && !next.open ? was : next;
}

const MANY_ROWS = 25_000;
let mockCursor: { id: number; next: number } | null = null;
function manyRows(from: number, to: number) {
  return Array.from({ length: to - from }, (_, i) => [from + i + 1]);
}

(window as any).__TAURI_INTERNALS__ = {
  invoke: async (cmd: string, args: unknown) => {
    await new Promise((r) => setTimeout(r, 80));
    const h = handlers[cmd];
    if (!h) throw `mock: unknown command ${cmd}`;
    return h(args);
  },
  transformCallback: () => 0,
  metadata: { currentWindow: { label: "main" }, currentWebview: { windowLabel: "main", label: "main" } },
};

export {};
