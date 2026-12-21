import { useCallback, useEffect, useRef, useState } from "react";
import { api, errorMessage, isSql, quoteIdent, type ConnectInfo, type ConnectionConfig, type ScriptResult, type StatementResult } from "./api";
import { consoleConnId } from "./consoleConn";
import type { ExplainOutput } from "./plan";
import { schema } from "./schema";
import { Sidebar } from "./components/Sidebar";
import { Workspace } from "./components/Workspace";
import { ConnectionDialog } from "./components/ConnectionDialog";
import { Toasts, toast } from "./components/Toasts";
import { ContextMenuHost } from "./components/ContextMenu";
import { ImportHost } from "./components/ImportDialog";
import { DialogHost } from "./components/Dialogs";
import { ParamsHost } from "./components/ParamsDialog";
import { TemplatesHost } from "./components/TemplatesDialog";
import { prepareExplain, prepareRun } from "./consoleRun";
import { editorNav } from "./editorNav";
import { CreateTableHost } from "./components/TableOps";
import { CompareHost, type CompareRef } from "./components/SchemaCompare";
import { DataCompareHost, dataCompareTitle, type DataCompareRef, type DataCompareTab } from "./components/DataCompare";
import { UpdateBanner } from "./components/UpdateBanner";
import { commands, history } from "./history";
import { CommandPalette } from "./components/CommandPalette";
import { SettingsDialog } from "./components/SettingsDialog";
import { disposeModel } from "./components/SqlEditor";
import type { QbQuery } from "./queryBuilder";
import { t, tn, useLang } from "./i18n";
import { confirmDialog } from "./components/Dialogs";
import { appendPage, crossesConfirm, dropCursor, pagedIndex, PAGE_SIZE } from "./paging";
import { resultEdits } from "./resultEdit";
import { redisApi } from "./redis";
import { commandLines } from "./redisCommands";
import { appendRun, cautionText, runError, toConfirm, type RedisLog } from "./redisConsole";
import { defaultTxMode, disconnectFirst, onSessionDrained, ranStatements, refreshTx, settleTransactions, txStore, type TxMode } from "./transactions";
import { DEFAULT_DB, appendMongoRun, cautionText as mongoCaution, mongoApi, mongoRunError, toConfirm as mongoToConfirm, type MongoLog } from "./mongo";

export interface ConsoleTab {
  id: string;
  /** "table" = data editor for `table`, "diagram" = ER diagram of `namespace`,
   *  "builder" = visual query editor, "compare" = schema comparison (source = connId / namespace),
   *  "datacompare" = data comparison (source = connId / namespace),
   *  "keys" = Redis key browser of database `namespace`, "redis" = Redis console,
   *  "collection" = MongoDB collection `table` of database `namespace`, "mongo" = MongoDB console;
   *  default is a SQL console. */
  kind?: "console" | "table" | "diagram" | "builder" | "compare" | "datacompare" | "keys" | "redis" | "collection" | "mongo";
  table?: string;
  view?: "data" | "structure" | "ddl";
  /** WHERE filter to apply when the table tab opens (relation navigation). */
  filter?: string;
  connId: string | null;
  namespace: string | null;
  title: string;
  sql: string;
  /** Visual query editor state ("builder" tabs). */
  query?: QbQuery;
  /** Target of a "compare" tab. */
  compare?: { targetConnId: string; targetNamespace: string };
  /** SQL console: Manual transactions (absent: Auto). */
  txMode?: TxMode;
  /** Target of a "datacompare" tab. */
  dataCompare?: DataCompareTab;
}

export interface ConnState {
  status: "idle" | "connecting" | "connected" | "error";
  info?: ConnectInfo;
  error?: string;
  /** The user disconnected: the tabs on the connection don't connect it again by themselves. */
  byUser?: boolean;
}

export interface RunState {
  running: boolean;
  result?: ScriptResult;
  startedAt?: number;
  /** The user pressed Stop: the resulting error is a cancellation, not a failure. */
  cancelled?: boolean;
  /** Fetching more rows of a result that stopped at the row cap ("all": until the end). */
  loading?: "more" | "all";
  /** The SQL that gave `result` (to match each result to its statement). */
  sql?: string;
  /** The execution plan of `sql` (Explain), shown instead of results. */
  explain?: ExplainOutput;
  /** Explain is running (with ANALYZE or not). */
  explaining?: { analyze: boolean };
  /** A Redis console's commands and replies. */
  redis?: RedisLog;
  /** A MongoDB console's statements and results. */
  mongo?: MongoLog;
}

const STORAGE_KEY = "rustgrip.consoles.v1";

function loadConsoles(): { tabs: ConsoleTab[]; active: string | null } {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (raw) return JSON.parse(raw);
  } catch {
    /* storage unavailable: start fresh */
  }
  return { tabs: [], active: null };
}

let counter = 0;
const newId = () => `c${Date.now().toString(36)}${(counter++).toString(36)}`;

export default function App() {
  // The whole tree re-renders in the new language (no memoized components).
  useLang();
  const [connections, setConnections] = useState<ConnectionConfig[]>([]);
  const [folders, setFolders] = useState<string[]>([]);
  const [conn, setConn] = useState<Record<string, ConnState>>({});
  const [tabs, setTabs] = useState<ConsoleTab[]>(() => loadConsoles().tabs);
  const [active, setActive] = useState<string | null>(() => loadConsoles().active);
  const [runs, setRuns] = useState<Record<string, RunState>>({});
  const [dialog, setDialog] = useState<{ editing: ConnectionConfig | null; preset?: Partial<ConnectionConfig> } | null>(null);
  const tabsRef = useRef(tabs);
  tabsRef.current = tabs;
  const runsRef = useRef(runs);
  runsRef.current = runs;
  const connectionsRef = useRef(connections);
  connectionsRef.current = connections;
  const connName = (id: string) => connectionsRef.current.find((c) => c.id === id)?.name ?? "?";

  useEffect(() => {
    api.listConnections().then(setConnections, (e) => toast.error(errorMessage(e)));
    api.listFolders().then(setFolders, (e) => toast.error(errorMessage(e)));
  }, []);

  // Persist consoles (debounced) so SQL survives restarts, like DataGrip scratch consoles.
  useEffect(() => {
    const t = setTimeout(() => {
      try {
        localStorage.setItem(STORAGE_KEY, JSON.stringify({ tabs, active }));
      } catch {
        /* ignore */
      }
    }, 400);
    return () => clearTimeout(t);
  }, [tabs, active]);

  const connect = useCallback(async (id: string): Promise<ConnectInfo | null> => {
    setConn((s) => ({ ...s, [id]: { ...s[id], status: "connecting", error: undefined } }));
    try {
      const info = await api.connect(id);
      // A session kept by the backend may be in a transaction (errors: not a SQL session).
      refreshTx(id);
      setConn((s) => ({ ...s, [id]: { status: "connected", info } }));
      return info;
    } catch (e) {
      const error = errorMessage(e);
      setConn((s) => ({ ...s, [id]: { status: "error", error } }));
      toast.error(error);
      return null;
    }
  }, []);

  const disconnect = useCallback(async (id: string, byUser = false) => {
    // Closing the session ends its transaction: commit or roll it back first.
    if (!(await settleTransactions([id], (c) => connName(c), "disconnect"))) return false;
    await api.disconnect(id).catch(() => {});
    txStore.clear(id);
    schema.clear(id);
    setConn((s) => ({ ...s, [id]: { status: "idle", ...(byUser ? { byUser } : {}) } }));
    return true;
  }, []);

  const openConsole = useCallback(
    (connId: string | null, namespace: string | null = null, sql = "") => {
      const c = connections.find((x) => x.id === connId);
      if (c?.kind === "clickhouse") {
        toast.info(t("ClickHouse connections list their databases; the SQL console comes in a later version."));
        if (connId && conn[connId]?.status !== "connected") connect(connId);
        return "";
      }
      // A Redis connection gets a Redis console; its namespace is the database index.
      // A MongoDB connection a MongoDB console; its namespace is the database ("test" by default).
      const redis = c?.kind === "redis";
      const mongo = c?.kind === "mongo";
      const kind = redis ? "redis" : mongo ? "mongo" : "console";
      const sameConn = tabsRef.current.filter((t) => t.connId === connId && (t.kind ?? "console") === kind).length;
      const tab: ConsoleTab = {
        id: newId(),
        ...(redis || mongo ? { kind } : {}),
        connId,
        namespace: namespace ?? (c?.database || (redis ? "0" : mongo ? DEFAULT_DB : null)),
        title: c ? (sameConn ? `${c.name} (${sameConn + 1})` : c.name) : "Console",
        sql,
        ...(kind === "console" && defaultTxMode() === "manual" ? { txMode: "manual" as const } : {}),
      };
      setTabs((t) => [...t, tab]);
      setActive(tab.id);
      if (connId && conn[connId]?.status !== "connected") connect(connId);
      return tab.id;
    },
    [connections, conn, connect],
  );

  const openTable = useCallback(
    (connId: string, namespace: string, table: string, view: "data" | "structure" = "data", filter?: string) => {
      const existing = tabsRef.current.find((t) => t.kind === "table" && t.connId === connId && t.namespace === namespace && t.table === table);
      if (existing) {
        setTabs((ts) => ts.map((t) => (t.id === existing.id ? { ...t, view, filter: filter ?? t.filter } : t)));
        return setActive(existing.id);
      }
      const tab: ConsoleTab = { id: newId(), kind: "table", connId, namespace, table, title: table, sql: "", view, filter };
      setTabs((t) => [...t, tab]);
      setActive(tab.id);
    },
    [],
  );

  // Go to definition in a console: a table's tab, or its structure for a column.
  useEffect(() => editorNav.onOpen((r) => openTable(r.connId, r.namespace, r.table, r.column ? "structure" : "data")), [openTable]);

  /** Closes several tabs at once; the active tab moves to the nearest survivor. */
  const closeTabs = useCallback(async (ids: string[]) => {
    if (!ids.length) return;
    const gone = new Set(ids);
    // The last console of a connection with a transaction open: commit or roll it back first
    // (other consoles of the connection share its session, and show the transaction).
    const sqlConsole = (x: ConsoleTab) => (x.kind ?? "console") === "console" && !!x.connId;
    const closing = tabsRef.current.filter((x) => gone.has(x.id) && sqlConsole(x)).map((x) => x.connId!);
    const last = closing.filter((c) => !tabsRef.current.some((x) => !gone.has(x.id) && sqlConsole(x) && x.connId === c));
    if (!(await settleTransactions(last, connName, "close"))) return;
    ids.forEach(disposeModel);
    ids.forEach(resultEdits.clear);
    // A result left open past the row cap holds its connection: let it go.
    for (const id of ids) {
      const tab = tabsRef.current.find((x) => x.id === id);
      const result = runsRef.current[id]?.result;
      const at = result ? pagedIndex(result) : -1;
      if (tab?.connId && result && at >= 0) api.releaseRows(tab.connId, result.results[at].cursor!).catch(() => {});
      // Same for a MongoDB console's cursors.
      for (const e of runsRef.current[id]?.mongo?.entries ?? []) {
        if (tab?.connId && e.open && e.reply?.type === "docs" && e.reply.cursor !== null) mongoApi.release(tab.connId, e.reply.cursor).catch(() => {});
      }
    }
    setTabs((t) => {
      const next = t.filter((x) => !gone.has(x.id));
      setActive((a) => {
        if (!a || !gone.has(a)) return a;
        const idx = t.findIndex((x) => x.id === a);
        // Prefer the closest remaining tab to the right, then to the left.
        const after = t.slice(idx + 1).find((x) => !gone.has(x.id));
        const before = t.slice(0, idx).reverse().find((x) => !gone.has(x.id));
        return (after ?? before)?.id ?? null;
      });
      return next;
    });
  }, []);

  const closeConsole = useCallback((id: string) => closeTabs([id]), [closeTabs]);

  /** The Redis key browser of one database (one tab per connection and database). */
  const openKeys = useCallback(
    (connId: string, db: number) => {
      const ns = String(db);
      const existing = tabsRef.current.find((t) => t.kind === "keys" && t.connId === connId && t.namespace === ns);
      if (existing) return setActive(existing.id);
      const c = connections.find((x) => x.id === connId);
      const tab: ConsoleTab = { id: newId(), kind: "keys", connId, namespace: ns, title: `${c?.name ?? "Redis"} · db${db}`, sql: "" };
      setTabs((t) => [...t, tab]);
      setActive(tab.id);
      if (conn[connId]?.status !== "connected") connect(connId);
    },
    [connections, conn, connect],
  );

  /** A MongoDB collection (one tab per connection, database and collection). */
  const openCollection = useCallback(
    (connId: string, db: string, collection: string) => {
      const existing = tabsRef.current.find((t) => t.kind === "collection" && t.connId === connId && t.namespace === db && t.table === collection);
      if (existing) return setActive(existing.id);
      const tab: ConsoleTab = { id: newId(), kind: "collection", connId, namespace: db, table: collection, title: collection, sql: "" };
      setTabs((t) => [...t, tab]);
      setActive(tab.id);
      if (conn[connId]?.status !== "connected") connect(connId);
    },
    [conn, connect],
  );

  const openDiagram = useCallback((connId: string, namespace: string) => {
    const existing = tabsRef.current.find((t) => t.kind === "diagram" && t.connId === connId && t.namespace === namespace);
    if (existing) return setActive(existing.id);
    const tab: ConsoleTab = { id: newId(), kind: "diagram", connId, namespace, title: `${t("ER")} · ${namespace}`, sql: "" };
    setTabs((t) => [...t, tab]);
    setActive(tab.id);
  }, []);

  const openBuilder = useCallback(
    (connId: string, namespace: string | null) => {
      if (!isSql(connections.find((c) => c.id === connId)?.kind)) return;
      const ns = namespace ?? connections.find((c) => c.id === connId)?.database ?? conn[connId]?.info?.namespaces[0] ?? "";
      const n = tabsRef.current.filter((t) => t.kind === "builder" && t.connId === connId && t.namespace === ns).length;
      const tab: ConsoleTab = { id: newId(), kind: "builder", connId, namespace: ns, title: `${t("Query")} · ${ns}${n ? ` (${n + 1})` : ""}`, sql: "" };
      setTabs((t) => [...t, tab]);
      setActive(tab.id);
      if (conn[connId]?.status !== "connected") connect(connId);
    },
    [connections, conn, connect],
  );

  const openCompare = useCallback((source: CompareRef, target: CompareRef) => {
    const tab: ConsoleTab = {
      id: newId(),
      kind: "compare",
      connId: source.connId,
      namespace: source.namespace,
      compare: { targetConnId: target.connId, targetNamespace: target.namespace },
      title: `${t("Compare")} · ${source.namespace} → ${target.namespace}`,
      sql: "",
    };
    setTabs((t) => [...t, tab]);
    setActive(tab.id);
  }, []);

  const openDataCompare = useCallback((source: DataCompareRef, target: DataCompareRef) => {
    const tab: ConsoleTab = {
      id: newId(),
      kind: "datacompare",
      connId: source.connId,
      namespace: source.namespace,
      dataCompare: { targetConnId: target.connId, targetNamespace: target.namespace, table: source.table, targetTable: target.table, fresh: true },
      title: dataCompareTitle(source.table ?? source.namespace, target.table ?? target.namespace),
      sql: "",
    };
    setTabs((t) => [...t, tab]);
    setActive(tab.id);
  }, []);

  const duplicateTab = useCallback((id: string) => {
    const src = tabsRef.current.find((t) => t.id === id);
    if (!src) return;
    const copy: ConsoleTab = { ...src, id: newId(), title: src.kind === "table" ? src.title : `${src.title} (copy)` };
    setTabs((t) => {
      const i = t.findIndex((x) => x.id === id);
      return [...t.slice(0, i + 1), copy, ...t.slice(i + 1)];
    });
    setActive(copy.id);
  }, []);

  const updateTab = useCallback((id: string, patch: Partial<ConsoleTab>) => {
    setTabs((t) => t.map((x) => (x.id === id ? { ...x, ...patch } : x)));
  }, []);

  /** Redis console: asks before dangerous commands (the backend refuses them otherwise), runs the
   *  lines on the console connection, adds the replies to the tab's log. */
  const runRedis = useCallback(
    async (tab: ConsoleTab, text: string) => {
      const connId = tab.connId!;
      const lines = commandLines(text);
      if (!lines.length) return;
      let confirmed = false;
      try {
        const ask = toConfirm(await redisApi.check(lines));
        if (ask.dangerous.length || ask.keys.length) {
          const list = [...ask.dangerous, ...ask.keys];
          confirmed = await confirmDialog({
            title: ask.dangerous.length ? t("Run a dangerous command?") : t("KEYS blocks the server"),
            message: (
              <>
                <p>{ask.dangerous.length ? t("These commands can delete data in bulk, stop the server or change its configuration:") : cautionText("keys")}</p>
                <pre className="redis-confirm">{list.join("\n")}</pre>
              </>
            ),
            confirmLabel: t("Run"),
            danger: ask.dangerous.length > 0,
          });
          if (!confirmed) return;
        }
      } catch (e) {
        return toast.error(errorMessage(e));
      }
      if (conn[connId]?.status !== "connected") {
        if (!(await connect(connId))) return;
      }
      const startedAt = Date.now();
      const db = Number(tab.namespace ?? 0) || 0;
      cancelledTabs.current.delete(tab.id);
      setRuns((r) => ({ ...r, [tab.id]: { ...r[tab.id], running: true, cancelled: false, startedAt } }));
      try {
        const res = await redisApi.run(connId, db, lines, confirmed);
        setRuns((r) => ({ ...r, [tab.id]: { ...r[tab.id], running: false, redis: appendRun(r[tab.id]?.redis, res, db) } }));
        if (String(res.db) !== (tab.namespace ?? "0")) setTabs((ts) => ts.map((x) => (x.id === tab.id ? { ...x, namespace: String(res.db) } : x)));
        history.add(
          {
            connId,
            connName: connections.find((c) => c.id === connId)?.name ?? "?",
            namespace: String(db),
            sql: text,
            at: startedAt,
            ms: Date.now() - startedAt,
            rows: res.entries.length,
            error: runError(res),
            cancelled: res.cancelled,
          },
          "redis",
        );
      } catch (e) {
        setRuns((r) => ({ ...r, [tab.id]: { ...r[tab.id], running: false } }));
        toast.error(errorMessage(e));
      }
    },
    [conn, connect, connections],
  );

  /** MongoDB console: asks before dangerous statements (the backend doesn't run them otherwise),
   *  runs them in the tab's database, adds the results to the tab's log. */
  const runMongo = useCallback(
    async (tab: ConsoleTab, text: string) => {
      const connId = tab.connId!;
      let confirmed = false;
      try {
        const checks = await mongoApi.check(text);
        if (!checks.length) return;
        const ask = mongoToConfirm(checks);
        if (ask.length) {
          confirmed = await confirmDialog({
            title: t("Run a dangerous statement?"),
            message: (
              <>
                {ask.map((a, i) => (
                  <div key={i}>
                    <p>{t("In {db}: {why}.", { db: tab.namespace || DEFAULT_DB, why: mongoCaution(a.reason) })}</p>
                    <pre className="redis-confirm">{a.statement}</pre>
                  </div>
                ))}
              </>
            ),
            confirmLabel: t("Run"),
            danger: true,
          });
          if (!confirmed) return;
        }
      } catch (e) {
        return toast.error(errorMessage(e));
      }
      if (conn[connId]?.status !== "connected") {
        if (!(await connect(connId))) return;
      }
      const startedAt = Date.now();
      const db = tab.namespace || DEFAULT_DB;
      cancelledTabs.current.delete(tab.id);
      setRuns((r) => ({ ...r, [tab.id]: { ...r[tab.id], running: true, cancelled: false, startedAt } }));
      try {
        const res = await mongoApi.run(connId, db, text, confirmed);
        setRuns((r) => ({ ...r, [tab.id]: { ...r[tab.id], running: false, mongo: appendMongoRun(r[tab.id]?.mongo, res) } }));
        if (res.db !== db) setTabs((ts) => ts.map((x) => (x.id === tab.id ? { ...x, namespace: res.db } : x)));
        history.add(
          {
            connId,
            connName: connections.find((c) => c.id === connId)?.name ?? "?",
            namespace: db,
            sql: text,
            at: startedAt,
            ms: Date.now() - startedAt,
            rows: res.entries.length,
            error: mongoRunError(res),
            cancelled: res.cancelled,
          },
          "mongo",
        );
      } catch (e) {
        setRuns((r) => ({ ...r, [tab.id]: { ...r[tab.id], running: false } }));
        toast.error(errorMessage(e));
      }
    },
    [conn, connect, connections],
  );

  /** The next page of a console result's documents. */
  const moreMongo = useCallback(async (tabId: string, entryId: number) => {
    const tab = tabsRef.current.find((x) => x.id === tabId);
    const entry = runsRef.current[tabId]?.mongo?.entries.find((e) => e.id === entryId);
    if (!tab?.connId || entry?.reply?.type !== "docs" || entry.reply.cursor === null) return;
    try {
      const page = await mongoApi.more(tab.connId, entry.reply.cursor);
      setRuns((r) => {
        const log = r[tabId]?.mongo;
        if (!log) return r;
        const entries = log.entries.map((e) => (e.id === entryId ? { ...e, more: [...(e.more ?? []), ...page.docs], open: page.more } : e));
        return { ...r, [tabId]: { ...r[tabId], mongo: { entries } } };
      });
    } catch (e) {
      setRuns((r) => {
        const log = r[tabId]?.mongo;
        if (!log) return r;
        return { ...r, [tabId]: { ...r[tabId], mongo: { entries: log.entries.map((x) => (x.id === entryId ? { ...x, open: false } : x)) } } };
      });
      toast.error(errorMessage(e));
    }
  }, []);

  const run = useCallback(
    async (tabId: string, sql: string) => {
      const tab = tabsRef.current.find((t) => t.id === tabId);
      if (!tab?.connId || !sql.trim()) return;
      if (connections.find((c) => c.id === tab.connId)?.kind === "redis") return runRedis(tab, sql);
      if (connections.find((c) => c.id === tab.connId)?.kind === "mongo") return runMongo(tab, sql);
      // Edits of the current results are lost with them.
      const pending = resultEdits.pending(tabId);
      if (pending) {
        const discard = await confirmDialog({
          title: t("Unsaved changes"),
          message: tn(pending, "Discard {n} unsaved change?", "Discard {n} unsaved changes?"),
          confirmLabel: t("Discard and run"),
          danger: true,
        });
        if (!discard) return;
      }
      const prepared = await prepareRun(sql, connections.find((c) => c.id === tab.connId)?.kind);
      if (!prepared) return;
      resultEdits.clear(tabId);
      if (conn[tab.connId]?.status !== "connected") {
        if (!(await connect(tab.connId))) return;
      }
      const startedAt = Date.now();
      runGen.current.set(tabId, (runGen.current.get(tabId) ?? 0) + 1);
      cancelledTabs.current.delete(tabId);
      setRuns((r) => ({ ...r, [tabId]: { ...r[tabId], running: true, cancelled: false, startedAt, explaining: undefined } }));
      try {
        const result = await api.execute(tab.connId, sql, tab.namespace, tab.txMode === "manual", prepared.bound);
        txStore.update(tab.connId, result.tx, ranStatements(result));
        setRuns((r) => ({ ...r, [tabId]: { running: false, result, sql, cancelled: r[tabId]?.cancelled } }));
        const withRows = result.results.filter((x) => x.columns.length);
        history.add({
          connId: tab.connId,
          connName: connections.find((c) => c.id === tab.connId)?.name ?? "?",
          namespace: tab.namespace,
          sql,
          at: startedAt,
          ms: Date.now() - startedAt,
          rows: withRows.length ? withRows.reduce((n, x) => n + x.rows.length, 0) : result.results.reduce((n, x) => n + x.rowsAffected, 0),
          error: result.error,
          cancelled: cancelledTabs.current.has(tabId),
        }, connections.find((c) => c.id === tab.connId)?.kind);
        // DDL may have changed the schema: drop the cache so the tree reloads.
        if (/^\s*(create|alter|drop|rename)\b/im.test(sql)) schema.clear(tab.connId);
      } catch (e) {
        setRuns((r) => ({ ...r, [tabId]: { running: false, result: { results: [], error: errorMessage(e), elapsedMs: 0 } } }));
        refreshTx(tab.connId);
      }
    },
    [conn, connect, connections, runRedis, runMongo],
  );

  /** The execution plan of one statement, shown in the results panel. Errors show like a query's. */
  const explain = useCallback(
    async (tabId: string, sql: string, analyze: boolean) => {
      const tab = tabsRef.current.find((t) => t.id === tabId);
      if (!tab?.connId || !sql.trim()) return;
      const pending = resultEdits.pending(tabId);
      if (pending) {
        const discard = await confirmDialog({
          title: t("Unsaved changes"),
          message: tn(pending, "Discard {n} unsaved change?", "Discard {n} unsaved changes?"),
          confirmLabel: t("Discard and explain"),
          danger: true,
        });
        if (!discard) return;
      }
      const prepared = await prepareExplain(sql, connections.find((c) => c.id === tab.connId)?.kind);
      if (!prepared) return;
      resultEdits.clear(tabId);
      if (conn[tab.connId]?.status !== "connected") {
        if (!(await connect(tab.connId))) return;
      }
      runGen.current.set(tabId, (runGen.current.get(tabId) ?? 0) + 1);
      cancelledTabs.current.delete(tabId);
      setRuns((r) => ({ ...r, [tabId]: { ...r[tabId], running: true, cancelled: false, startedAt: Date.now(), explaining: { analyze } } }));
      try {
        const out = await api.explain(tab.connId, sql, tab.namespace, analyze, prepared.bound);
        setRuns((r) => ({ ...r, [tabId]: { running: false, explain: out, sql } }));
        refreshTx(tab.connId);
      } catch (e) {
        refreshTx(tab.connId);
        setRuns((r) => ({
          ...r,
          [tabId]: { running: false, sql, cancelled: r[tabId]?.cancelled, result: { results: [], error: errorMessage(e), elapsedMs: 0 } },
        }));
      }
    },
    [conn, connect, connections],
  );

  const cancelledTabs = useRef(new Set<string>());
  /** Bumped by each run of a tab, so a page loading for the previous result is dropped. */
  const runGen = useRef(new Map<string, number>());
  /** Tabs loading more rows; `stop` ends "Load all" after the current page. */
  const loading = useRef(new Map<string, { stop: boolean }>());

  const loadMore = useCallback(async (tabId: string, all: boolean) => {
    const connId = tabsRef.current.find((t) => t.id === tabId)?.connId;
    let result = runsRef.current[tabId]?.result;
    if (!connId || !result || loading.current.has(tabId)) return;
    const job = { stop: false };
    loading.current.set(tabId, job);
    const gen = runGen.current.get(tabId);
    const current = () => runGen.current.get(tabId) === gen;
    const update = (patch: Partial<RunState>) => current() && setRuns((r) => ({ ...r, [tabId]: { ...r[tabId], ...patch } }));
    update({ loading: all ? "all" : "more" });
    try {
      for (;;) {
        const at = pagedIndex(result);
        if (at < 0) break;
        const before = result.results[at].rows.length;
        let page;
        try {
          page = await api.fetchRows(connId, result.results[at].cursor!, PAGE_SIZE);
        } catch (e) {
          if (current()) {
            update({ result: dropCursor(result) });
            toast.error(errorMessage(e));
          }
          break;
        }
        if (!current()) break;
        // Rows saved meanwhile (edited in place) are in the latest copy.
        result = appendPage(runsRef.current[tabId]?.result ?? result, page);
        update({ result });
        if (!all || !page.more || job.stop) break;
        if (crossesConfirm(before, before + page.rows.length)) {
          const go = await confirmDialog({
            title: t("Load all rows"),
            message: t("{n} rows are loaded and there are more. Keep loading until the end? A very large result uses a lot of memory.", {
              n: before + page.rows.length,
            }),
            confirmLabel: t("Keep loading"),
          });
          if (!go || job.stop || !current()) break;
        }
      }
    } finally {
      loading.current.delete(tabId);
      update({ loading: undefined });
      // Once the result is read to its end, the state can be read again.
      refreshTx(connId);
    }
  }, []);

  /** Puts a console result edited in place (and saved) back into its run. */
  const patchResult = useCallback((tabId: string, index: number, set: StatementResult) => {
    setRuns((r) => {
      const run = r[tabId];
      if (!run?.result?.results[index]) return r;
      const results = run.result.results.slice();
      results[index] = set;
      const next = { ...r, [tabId]: { ...run, result: { ...run.result, results } } };
      runsRef.current = next;
      return next;
    });
  }, []);

  const stopLoading = useCallback((tabId: string) => {
    const job = loading.current.get(tabId);
    if (job) job.stop = true;
  }, []);
  const cancel = useCallback(async (tabId: string) => {
    const tab = tabsRef.current.find((t) => t.id === tabId);
    if (!tab?.connId) return;
    cancelledTabs.current.add(tabId);
    setRuns((r) => ({ ...r, [tabId]: { ...r[tabId], cancelled: true } }));
    try {
      await api.cancelQuery(tab.connId);
    } catch (e) {
      toast.error(t("Couldn't cancel: {error}", { error: errorMessage(e) }));
    }
  }, []);

  const saved = async (c: ConnectionConfig) => {
    setConnections((list) => (list.some((x) => x.id === c.id) ? list.map((x) => (x.id === c.id ? c : x)) : [...list, c]));
    setDialog(null);
    if (c.folder && !folders.includes(c.folder)) setFolders((f) => [...f, c.folder!]);
    // The new settings apply on the next connection. Kept connected (its transaction): said so.
    if (!(await disconnectFirst(conn[c.id]?.status === "connected", () => disconnect(c.id)))) {
      toast.info(t("Still connected with the previous settings: they apply once disconnected"));
    }
  };

  const remove = async (c: ConnectionConfig) => {
    const ok = await confirmDialog({
      title: t("Delete connection"),
      message: t("Delete the connection “{name}” and its stored passwords? The database itself isn't touched.", { name: c.name }),
      confirmLabel: t("Delete"),
      danger: true,
    });
    if (!ok) return;
    // Its transaction is settled first; Cancel keeps the connection.
    if (!(await disconnectFirst(conn[c.id]?.status === "connected", () => disconnect(c.id)))) return;
    try {
      await api.deleteConnection(c.id);
      setConnections((list) => list.filter((x) => x.id !== c.id));
      setTabs((t) => t.map((x) => (x.connId === c.id ? { ...x, connId: null } : x)));
    } catch (e) {
      toast.error(errorMessage(e));
    }
  };

  // Commit, Rollback and edits saved in a transaction finish what was paused on the session:
  // the results reading from it can't load more rows.
  useEffect(
    () =>
      onSessionDrained((connId) =>
        setRuns((r) => {
          let next = r;
          for (const tab of tabsRef.current) {
            const res = r[tab.id]?.result;
            if (tab.connId === connId && res && pagedIndex(res) >= 0) next = { ...next, [tab.id]: { ...next[tab.id], result: dropCursor(res) } };
          }
          return next;
        }),
      ),
    [],
  );

  // Quitting with a transaction open asks first (not in the browser's mocked backend).
  useEffect(() => {
    if (!(window as any).__TAURI_INTERNALS__?.metadata) return;
    let off: (() => void) | undefined;
    let disposed = false;
    let quitting = false;
    import("@tauri-apps/api/window").then(async ({ getCurrentWindow }) => {
      const w = getCurrentWindow();
      const unlisten = await w.onCloseRequested(async (e) => {
        if (quitting || !txStore.open().length) return;
        e.preventDefault();
        if (await settleTransactions(txStore.open(), connName, "quit")) {
          quitting = true;
          await w.destroy();
        }
      });
      if (disposed) unlisten();
      else off = unlisten;
    });
    return () => {
      disposed = true;
      off?.();
    };
  }, []);

  const [paletteOpen, setPaletteOpen] = useState(false);
  useEffect(() => commands.on("palette:open", () => setPaletteOpen(true)), []);
  const [settingsOpen, setSettingsOpen] = useState(false);
  useEffect(() => commands.on("settings:open", () => setSettingsOpen(true)), []);
  useEffect(() => {
    // Capture phase: Ctrl+K must win over the SQL editor's own Ctrl+K chords.
    const onKey = (e: KeyboardEvent) => {
      const k = e.key.toLowerCase();
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && (k === "k" || k === "p")) {
        e.preventDefault();
        e.stopPropagation();
        setPaletteOpen((o) => !o);
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);

  // Global shortcuts
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const mod = e.ctrlKey || e.metaKey;
      if (mod && e.key.toLowerCase() === "t") {
        e.preventDefault();
        const cur = tabsRef.current.find((t) => t.id === active);
        const connId = consoleConnId(connections, cur?.connId);
        openConsole(connId, connId === cur?.connId ? (cur?.namespace ?? null) : null);
      } else if (mod && e.key.toLowerCase() === "w" && active) {
        e.preventDefault();
        closeConsole(active);
      } else if (mod && e.key.toLowerCase() === "n" && e.shiftKey) {
        e.preventDefault();
        setDialog({ editing: null });
      } else if (mod && !e.shiftKey && !e.altKey && e.key === ",") {
        e.preventDefault();
        // Not on top of another dialog (connection, palette...): it would stack two modals.
        if (!document.querySelector(".modal-backdrop")) setSettingsOpen(true);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [active, connections, openConsole, closeConsole]);

  return (
    <div className="app">
      <Sidebar
        connections={connections}
        folders={folders}
        conn={conn}
        onConnect={connect}
        onDisconnect={(id) => disconnect(id, true)}
        onNew={(preset) => setDialog({ editing: null, preset })}
        onFoldersChanged={setFolders}
        onConnectionChanged={(c) => setConnections((list) => list.map((x) => (x.id === c.id ? c : x)))}
        onReloadConnections={() => api.listConnections().then(setConnections, (e) => toast.error(errorMessage(e)))}
        onEdit={(c) => setDialog({ editing: c })}
        onDelete={remove}
        onOpenConsole={openConsole}
        onOpenTable={openTable}
        onTableRenamed={(connId, ns, from, to) =>
          setTabs((ts) => ts.map((t) => (t.kind === "table" && t.connId === connId && t.namespace === ns && t.table === from ? { ...t, table: to, title: to } : t)))
        }
        onOpenDiagram={openDiagram}
        onOpenBuilder={openBuilder}
        onOpenKeys={openKeys}
        onOpenCollection={openCollection}
        onTableDropped={(connId, ns, table) =>
          closeTabs(tabsRef.current.filter((t) => t.kind === "table" && t.connId === connId && t.namespace === ns && t.table === table).map((t) => t.id))
        }
      />
      <Workspace
        tabs={tabs}
        active={active}
        connections={connections}
        conn={conn}
        runs={runs}
        onSelect={setActive}
        onClose={closeConsole}
        onCloseMany={closeTabs}
        onDuplicate={duplicateTab}
        onNewConsole={() => openConsole(consoleConnId(connections))}
        onUpdate={updateTab}
        onRun={run}
        onExplain={explain}
        onCancel={cancel}
        onLoadMore={loadMore}
        onStopLoading={stopLoading}
        onPatchResult={patchResult}
        onOpenConsole={openConsole}
        onNewConnection={() => setDialog({ editing: null })}
        onConnect={connect}
        onOpenTable={openTable}
        onOpenKeys={openKeys}
        onOpenCollection={openCollection}
        onMongoMore={moreMongo}
        onClearLog={(tabId) =>
          setRuns((r) => ({ ...r, [tabId]: { ...r[tabId], redis: { entries: [], multi: r[tabId]?.redis?.multi ?? false }, mongo: { entries: [] } } }))
        }
      />
      {dialog && (
        <ConnectionDialog editing={dialog.editing} preset={dialog.preset} folders={folders} onClose={() => setDialog(null)} onSaved={saved} />
      )}
      {settingsOpen && <SettingsDialog onClose={() => setSettingsOpen(false)} />}
      {paletteOpen && (
        <CommandPalette
          connections={connections}
          conn={conn}
          tabs={tabs}
          activeTab={active}
          onClose={() => setPaletteOpen(false)}
          onOpenTable={openTable}
          onOpenConsole={openConsole}
          onSelectTab={setActive}
          onConnect={connect}
          onNewConnection={() => setDialog({ editing: null })}
          onHistory={() => commands.emit("history:open")}
          onOpenBuilder={openBuilder}
          onOpenKeys={openKeys}
          onCloseAll={() => closeTabs(tabsRef.current.map((t) => t.id))}
          quote={(connId, name) => {
            const kind = connections.find((c) => c.id === connId)?.kind;
            return kind ? quoteIdent(kind, name) : name;
          }}
        />
      )}
      <Toasts />
      <ContextMenuHost />
      <ImportHost />
      <CreateTableHost />
      <CompareHost connections={connections} conn={conn} onConnect={connect} onOpen={openCompare} />
      <DataCompareHost connections={connections} conn={conn} onConnect={connect} onOpen={openDataCompare} />
      <DialogHost />
      <ParamsHost />
      <TemplatesHost />
      <UpdateBanner />
    </div>
  );
}
