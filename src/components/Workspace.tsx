import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { ArrowRightToLine, Copy, Diff, FileJson, Gauge, GitCompareArrows, History, KeySquare, ListTree, Network, LoaderCircle, Play, Plug, Plus, Square, SquareTerminal, Star, StarPlus, Table, TableProperties, Unplug, X, XCircle, ListVideo, Workflow, WandSparkles } from "lucide-react";
import { isSql, type ConnectionConfig, type StatementResult } from "../api";
import { consoleConnId } from "../consoleConn";
import type { ConnState, ConsoleTab, RunState } from "../App";
import { schema } from "../schema";
import { SqlEditor, type SqlEditorHandle } from "./SqlEditor";
import { Elapsed, ResultsPanel } from "./ResultsPanel";
import { ConsoleFrame } from "./ConsoleFrame";
import { lineCount } from "../consoleStatus";
import { KindIcon } from "./KindIcon";
import { TableView } from "./TableView";
import { HistoryPanel } from "./HistoryPanel";
import { ErDiagram } from "./ErDiagram";
import { QueryBuilder } from "./QueryBuilder";
import { SchemaCompareView } from "./SchemaCompare";
import { DataCompareView } from "./DataCompare";
import { FavoritesPanel } from "./FavoritesPanel";
import { RedisConsole } from "./RedisConsole";
import { RedisBrowser } from "./RedisBrowser";
import { MongoConsole } from "./MongoConsole";
import { MongoCollection } from "./MongoCollection";
import { favorites, type Favorite } from "../favorites";
import { confirmDialog, promptDialog } from "./Dialogs";
import { toast } from "./Toasts";
import { ErrorBoundary } from "./ErrorBoundary";
import { commands, type HistoryEntry } from "../history";
import { openMenu } from "./ContextMenu";
import { t } from "../i18n";
import { getKeywordCase, KEYWORD_CASES, setKeywordCase } from "../formatPrefs";
import { resultEdits } from "../resultEdit";
import { TxControls, TxTabMark } from "./TxControls";

interface Props {
  tabs: ConsoleTab[];
  active: string | null;
  connections: ConnectionConfig[];
  conn: Record<string, ConnState>;
  runs: Record<string, RunState>;
  onSelect: (id: string) => void;
  onClose: (id: string) => void;
  onCloseMany: (ids: string[]) => void;
  onDuplicate: (id: string) => void;
  onNewConsole: () => void;
  onUpdate: (id: string, patch: Partial<ConsoleTab>) => void;
  onRun: (tabId: string, sql: string) => void;
  /** Execution plan of one statement (`analyze`: EXPLAIN ANALYZE). */
  onExplain: (tabId: string, sql: string, analyze: boolean) => void;
  onCancel: (tabId: string) => void;
  onLoadMore: (tabId: string, all: boolean) => void;
  onStopLoading: (tabId: string) => void;
  /** A console result edited in place was saved. */
  onPatchResult: (tabId: string, index: number, set: StatementResult) => void;
  onOpenConsole: (connId: string | null, namespace?: string | null, sql?: string) => string;
  onNewConnection: () => void;
  onConnect: (id: string) => Promise<unknown>;
  onOpenTable: (connId: string, namespace: string, table: string, view?: "data" | "structure", filter?: string) => void;
  onOpenKeys: (connId: string, db: number) => void;
  onOpenCollection: (connId: string, db: string, collection: string) => void;
  /** The next page of documents of a MongoDB console's result. */
  onMongoMore: (tabId: string, entryId: number) => void;
  /** Empties a Redis or MongoDB console's output. */
  onClearLog: (tabId: string) => void;
}

export function Workspace(p: Props) {
  const tab = p.tabs.find((t) => t.id === p.active) ?? null;
  const connection = p.connections.find((c) => c.id === tab?.connId) ?? null;
  const state = tab?.connId ? p.conn[tab.connId] : undefined;
  const run = tab ? p.runs[tab.id] : undefined;
  const editor = useRef<SqlEditorHandle>(null);
  // Tabs with unsaved changes: edited console results, and the open table's pending edits.
  const [tablePending, setTablePending] = useState<Record<string, number>>({});
  const editedResults = useSyncExternalStore(resultEdits.subscribe, () => p.tabs.map((x) => (resultEdits.pending(x.id) ? x.id : "")).join(","));
  const dirty = (id: string) => !!tablePending[id] || editedResults.split(",").includes(id);
  const tabbar = useRef<HTMLDivElement>(null);
  // Keep the active tab in view when it changes (many tabs scroll).
  useEffect(() => {
    tabbar.current?.querySelector(".tab.active")?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [p.active, p.tabs.length]);

  // Prefetch tables of the console's namespace so autocompletion is instant.
  useEffect(() => {
    if (tab?.connId && tab.namespace && state?.status === "connected" && isSql(connection?.kind)) {
      schema.tables(tab.connId, tab.namespace).catch(() => {});
    }
  }, [tab?.connId, tab?.namespace, state?.status, connection?.kind]);

  const [historyOpen, setHistoryOpen] = useState(false);
  useEffect(() => commands.on("history:open", () => setHistoryOpen(true)), []);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === "h") {
        e.preventDefault();
        setHistoryOpen(true);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  // A console tab on a Redis connection is a Redis console (both have the editor).
  const redisConsole = !!tab && (tab.kind === "redis" || ((tab.kind ?? "console") === "console" && connection?.kind === "redis"));
  const mongoConsole = !!tab && (tab.kind === "mongo" || ((tab.kind ?? "console") === "console" && connection?.kind === "mongo"));
  const isConsole = !!tab && (redisConsole || mongoConsole || (tab.kind ?? "console") === "console");
  const insertFromHistory = (e: HistoryEntry) => {
    if (isConsole && tab.connId === e.connId) editor.current?.insert(e.sql);
    else p.onOpenConsole(e.connId, e.namespace, e.sql);
  };
  const runFromHistory = (e: HistoryEntry) => {
    if (isConsole && tab.connId === e.connId) {
      editor.current?.insert(e.sql);
      p.onRun(tab.id, e.sql);
    } else {
      const id = p.onOpenConsole(e.connId, e.namespace, e.sql);
      // Let the new tab register before running in it (none opens for a connection without a console).
      if (id) setTimeout(() => p.onRun(id, e.sql), 50);
    }
  };

  const [favoritesOpen, setFavoritesOpen] = useState(false);
  useEffect(() => commands.on("favorites:open", () => setFavoritesOpen(true)), []);
  // A favorite opens on the connection it was saved from, or else the current one.
  const favoriteConn = (f: Favorite) => (p.connections.some((c) => c.id === f.connId) ? f.connId : consoleConnId(p.connections, tab?.connId));
  const openFavorite = (f: Favorite) => p.onOpenConsole(favoriteConn(f), null, f.sql);
  const runFavorite = (f: Favorite) => {
    const id = openFavorite(f);
    // Let the new tab register before running in it (none opens for a connection without a console).
    if (id) setTimeout(() => p.onRun(id, f.sql), 50);
  };
  const saveFavorite = async () => {
    if (!isConsole) return;
    const sql = editor.current?.selectionOrAll().trim();
    if (!sql) return toast.error(t("The console is empty"));
    const name = await promptDialog({ title: t("Save to favorites"), label: t("Name"), initial: sql.replace(/\s+/g, " ").slice(0, 60), confirmLabel: t("Save") });
    if (!name) return;
    const existing = favorites.find(name);
    const replace =
      !existing ||
      (await confirmDialog({
        title: t("Replace favorite"),
        message: t("A favorite named “{name}” already exists. Replace its query?", { name: existing.name }),
        confirmLabel: t("Replace"),
      }));
    if (!replace) return;
    favorites.save({ name, sql, connId: tab.connId });
    toast.success(t("Saved to favorites: {name}", { name }));
  };
  const saveFavoriteRef = useRef(saveFavorite);
  saveFavoriteRef.current = saveFavorite;
  useEffect(() => commands.on("favorites:save", () => saveFavoriteRef.current()), []);
  // Ctrl+Shift+S saves the console's query (or its selection) to the favorites.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && !e.altKey && e.key.toLowerCase() === "s") {
        e.preventDefault();
        saveFavoriteRef.current();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  // Format (toolbar button, command palette); right-click on the button picks the keyword case.
  const isConsoleRef = useRef(isConsole);
  isConsoleRef.current = isConsole && !redisConsole && !mongoConsole;
  useEffect(() => commands.on("console:format", () => isConsoleRef.current && editor.current?.format()), []);
  const formatMenu = (e: React.MouseEvent) =>
    openMenu(
      e,
      KEYWORD_CASES.map((k) => ({ label: t(k.label), hint: getKeywordCase() === k.id ? "✓" : undefined, run: () => setKeywordCase(k.id) })),
    );
  // Explain: the plan of the statement at the cursor; Analyze (remembered) also runs it.
  const [analyze, setAnalyze] = useState(() => readFlag(ANALYZE_KEY));
  const canAnalyze = connection?.kind !== "sqlite";
  const explainCurrent = (withAnalyze = analyze) => {
    if (!isConsole || redisConsole || mongoConsole || !tab.connId || run?.running) return;
    const sql = editor.current?.currentStatement();
    if (sql?.trim()) p.onExplain(tab.id, sql, withAnalyze && canAnalyze);
  };
  const explainRef = useRef(explainCurrent);
  explainRef.current = explainCurrent;
  useEffect(() => commands.on("explain:plain", () => explainRef.current(false)), []);
  useEffect(() => commands.on("explain:analyze", () => explainRef.current(true)), []);
  // Ctrl+Shift+E explains the statement at the cursor.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && !e.altKey && e.key.toLowerCase() === "e") {
        e.preventDefault();
        explainRef.current();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
  const toggleAnalyze = () => {
    setAnalyze(!analyze);
    writeFlag(ANALYZE_KEY, !analyze);
  };

  // Ctrl+F2 stops the running query (DataGrip's shortcut).
  useEffect(() => {
    if (!tab || !run?.running) return;
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key === "F2") {
        e.preventDefault();
        p.onCancel(tab.id);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [tab, run?.running, p]);

  return (
    <main className="workspace">
      <div
        className="tabbar"
        ref={tabbar}
        role="tablist"
        onWheel={(e) => {
          // A vertical wheel scrolls the tabs sideways.
          if (e.deltaY && !e.deltaX) e.currentTarget.scrollLeft += e.deltaY;
        }}
      >
        {p.tabs.map((tb) => {
          const c = p.connections.find((x) => x.id === tb.connId);
          const unsaved = dirty(tb.id);
          return (
            <div
              key={tb.id}
              className={`tab ${tb.id === p.active ? "active" : ""} ${unsaved ? "dirty" : ""}`}
              role="tab"
              aria-selected={tb.id === p.active}
              title={[tb.title, c && c.name !== tb.title ? c.name : null, unsaved ? t("Unsaved changes") : null].filter(Boolean).join(" · ")}
              onClick={() => p.onSelect(tb.id)}
              onMouseDown={(e) => e.button === 1 && e.preventDefault()}
              onAuxClick={(e) => e.button === 1 && p.onClose(tb.id)}
              onContextMenu={(e) => {
                const i = p.tabs.findIndex((x) => x.id === tb.id);
                const others = p.tabs.filter((x) => x.id !== tb.id).map((x) => x.id);
                const right = p.tabs.slice(i + 1).map((x) => x.id);
                openMenu(e, [
                  { label: t("Close"), hint: "Ctrl+W", icon: <X size={13} />, run: () => p.onClose(tb.id) },
                  { label: t("Close others"), icon: <XCircle size={13} />, disabled: !others.length, run: () => p.onCloseMany(others) },
                  { label: t("Close tabs to the right"), icon: <ArrowRightToLine size={13} />, disabled: !right.length, run: () => p.onCloseMany(right) },
                  { label: t("Close all"), icon: <XCircle size={13} />, danger: true, run: () => p.onCloseMany(p.tabs.map((x) => x.id)) },
                  "-",
                  { label: t("Duplicate"), icon: <Copy size={13} />, run: () => p.onDuplicate(tb.id) },
                  tb.kind === "table" && {
                    label: tb.view === "structure" ? t("Show data") : t("Show structure"),
                    icon: tb.view === "structure" ? <Table size={13} /> : <TableProperties size={13} />,
                    run: () => {
                      p.onSelect(tb.id);
                      p.onUpdate(tb.id, { view: tb.view === "structure" ? "data" : "structure" });
                    },
                  },
                ]);
              }}
              style={{ "--tab-color": c?.color || "var(--accent)" } as React.CSSProperties}
            >
              {tb.kind === "table" ? (
                <Table size={14} className="ic-table" />
              ) : tb.kind === "keys" ? (
                <KeySquare size={14} className="accent" />
              ) : tb.kind === "collection" ? (
                <FileJson size={14} className="ic-collection" />
              ) : tb.kind === "diagram" ? (
                <Network size={14} className="accent" />
              ) : tb.kind === "builder" ? (
                <Workflow size={14} className="accent" />
              ) : tb.kind === "compare" ? (
                <GitCompareArrows size={14} className="accent" />
              ) : tb.kind === "datacompare" ? (
                <Diff size={14} className="accent" />
              ) : c ? (
                <KindIcon kind={c.kind} size={15} />
              ) : (
                <SquareTerminal size={14} />
              )}
              <span className="tab-title">{tb.title}</span>
              {(tb.kind ?? "console") === "console" && isSql(c?.kind) && <TxTabMark connId={tb.connId} />}
              {p.runs[tb.id]?.running && <LoaderCircle size={12} className="spin" />}
              <button
                className="tab-close"
                title={t("Close ({shortcut})", { shortcut: "Ctrl+W" })}
                aria-label={t("Close")}
                onClick={(e) => {
                  e.stopPropagation();
                  p.onClose(tb.id);
                }}
              >
                {unsaved && <span className="tab-dirty" aria-hidden />}
                <X size={12} />
              </button>
            </div>
          );
        })}
        <button className="icon-btn tab-new" title={t("New console ({shortcut})", { shortcut: "Ctrl+T" })} aria-label={t("New console")} onClick={p.onNewConsole}>
          <Plus size={15} />
        </button>
      </div>

      {/* Not re-indented, to keep the tab content's history readable. */}
      <ErrorBoundary scope="tab" key={tab?.id ?? ""}>
      {!tab ? (
        <Welcome hasConnections={p.connections.length > 0} onNewConsole={p.onNewConsole} onNewConnection={p.onNewConnection} />
      ) : tab.connId && state?.status === "idle" && state.byUser && RECONNECTING_TABS.has(tab.kind ?? "") ? (
        <Disconnected name={connection?.name ?? ""} onConnect={() => p.onConnect(tab.connId!)} />
      ) : tab.kind === "diagram" && tab.connId && connection ? (
        <ErDiagram
          key={tab.id}
          connId={tab.connId}
          kind={connection.kind}
          namespace={tab.namespace ?? ""}
          onOpenTable={(ns, table, view) => p.onOpenTable(tab.connId!, ns, table, view)}
        />
      ) : tab.kind === "builder" && tab.connId && connection ? (
        <QueryBuilder
          key={tab.id}
          tab={tab}
          kind={connection.kind}
          connected={state?.status === "connected"}
          run={run}
          onEnsureConnected={() => (state?.status === "connecting" ? Promise.resolve() : p.onConnect(tab.connId!))}
          onChange={(query, sql) => p.onUpdate(tab.id, { query, sql })}
          onRun={(sql) => p.onRun(tab.id, sql)}
          onCancel={() => p.onCancel(tab.id)}
          paging={{ onLoadMore: (all) => p.onLoadMore(tab.id, all), onStop: () => p.onStopLoading(tab.id) }}
          onOpenConsole={(sql) => p.onOpenConsole(tab.connId, tab.namespace, sql)}
          onOpenTable={(table) => p.onOpenTable(tab.connId!, tab.namespace ?? "", table)}
        />
      ) : tab.kind === "compare" && tab.compare ? (
        <SchemaCompareView
          key={tab.id}
          tab={tab}
          connections={p.connections}
          conn={p.conn}
          onConnect={p.onConnect}
          onUpdate={(patch) => p.onUpdate(tab.id, patch)}
          onOpenConsole={(connId, ns, sql) => p.onOpenConsole(connId, ns, sql)}
        />
      ) : tab.kind === "datacompare" && tab.dataCompare ? (
        <DataCompareView
          key={tab.id}
          tab={tab}
          connections={p.connections}
          conn={p.conn}
          onConnect={p.onConnect}
          onUpdate={(patch) => p.onUpdate(tab.id, patch)}
          onOpenConsole={(connId, ns, sql) => p.onOpenConsole(connId, ns, sql)}
        />
      ) : tab.kind === "keys" && tab.connId ? (
        <RedisBrowser
          key={tab.id}
          connId={tab.connId}
          db={Number(tab.namespace ?? 0) || 0}
          state={state}
          onEnsureConnected={() => (state?.status === "connecting" ? Promise.resolve() : p.onConnect(tab.connId!))}
          onDb={(db) => {
            const c = connection;
            p.onUpdate(tab.id, { namespace: String(db), title: `${c?.name ?? "Redis"} · db${db}` });
          }}
          onOpenConsole={(text) => p.onOpenConsole(tab.connId, tab.namespace, text)}
        />
      ) : tab.kind === "collection" && tab.connId && tab.table ? (
        <MongoCollection
          key={tab.id}
          connId={tab.connId}
          db={tab.namespace ?? ""}
          collection={tab.table}
          state={state}
          onEnsureConnected={() => (state?.status === "connecting" ? Promise.resolve() : p.onConnect(tab.connId!))}
          onOpenConsole={(text) => p.onOpenConsole(tab.connId, tab.namespace, text)}
        />
      ) : mongoConsole ? (
        <MongoConsole
          key={tab.id}
          tab={tab}
          editor={editor}
          connections={p.connections}
          state={state}
          run={run}
          onUpdate={(patch) => p.onUpdate(tab.id, patch)}
          onRun={(text) => p.onRun(tab.id, text)}
          onCancel={() => p.onCancel(tab.id)}
          onClear={() => p.onClearLog(tab.id)}
          onMore={(entryId) => p.onMongoMore(tab.id, entryId)}
          onHistory={() => setHistoryOpen(true)}
          onFavorites={() => setFavoritesOpen(true)}
          onSaveFavorite={saveFavorite}
        />
      ) : redisConsole ? (
        <RedisConsole
          key={tab.id}
          tab={tab}
          editor={editor}
          connections={p.connections}
          state={state}
          run={run}
          onUpdate={(patch) => p.onUpdate(tab.id, patch)}
          onRun={(text) => p.onRun(tab.id, text)}
          onCancel={() => p.onCancel(tab.id)}
          onClear={() => p.onClearLog(tab.id)}
          onOpenKeys={(db) => tab.connId && p.onOpenKeys(tab.connId, db)}
          onHistory={() => setHistoryOpen(true)}
          onFavorites={() => setFavoritesOpen(true)}
          onSaveFavorite={saveFavorite}
        />
      ) : tab.kind === "table" && tab.connId && tab.table ? (
        <TableView
          key={tab.id}
          connId={tab.connId}
          kind={connection?.kind ?? null}
          mode={tab.view ?? "data"}
          onModeChange={(view) => p.onUpdate(tab.id, { view })}
          initialFilter={tab.filter}
          onOpenTable={(ns, table, view, filter) => p.onOpenTable(tab.connId!, ns, table, view, filter)}
          namespace={tab.namespace ?? ""}
          table={tab.table}
          connected={state?.status === "connected"}
          onEnsureConnected={() => (state?.status === "connecting" ? Promise.resolve() : p.onConnect(tab.connId!))}
          onPendingChange={(n) => setTablePending((m) => (!!m[tab.id] === !!n ? m : { ...m, [tab.id]: n }))}
        />
      ) : (
        <>
          <div className="toolbar console-toolbar">
            <div className="tb-group" role="group" aria-label={t("Run")}>
              {run?.running ? (
                <button className="btn btn-stop" onClick={() => p.onCancel(tab.id)} disabled={run.cancelled} title={t("Stop the running query ({shortcut})", { shortcut: "Ctrl+F2" })}>
                  <Square size={12} fill="currentColor" /> {run.cancelled ? t("Stopping…") : t("Stop")}
                  <Elapsed since={run.startedAt} />
                </button>
              ) : (
                <button className="btn btn-primary" disabled={!tab.connId} onClick={() => editor.current?.runCurrent()} title={t("Run statement at cursor ({shortcut})", { shortcut: "Ctrl+Enter" })}>
                  <Play size={14} fill="currentColor" /> {t("Run")}
                </button>
              )}
              <button className="btn" disabled={!tab.connId || run?.running} onClick={() => editor.current?.runAll()} title={t("Run whole script ({shortcut})", { shortcut: "Ctrl+Shift+Enter" })}>
                <ListVideo size={14} /> <span className="tb-label">{t("Run all")}</span>
              </button>
            </div>
            <div className="sep" />
            <div className="tb-group" role="group" aria-label={t("Statement tools")}>
              <button
                className="btn btn-ghost"
                disabled={!tab.connId || run?.running}
                onClick={() => explainCurrent()}
                title={t("Show the execution plan of the statement at cursor ({shortcut})", { shortcut: "Ctrl+Shift+E" })}
              >
                <ListTree size={14} /> <span className="tb-label">{t("Explain")}</span>
              </button>
              {canAnalyze && (
                <button
                  className={`btn btn-ghost btn-toggle ${analyze ? "on" : ""}`}
                  aria-pressed={analyze}
                  onClick={toggleAnalyze}
                  title={
                    connection?.kind === "postgres"
                      ? t("Analyze: Explain also runs the statement, for the actual times and row counts. On PostgreSQL it runs in a transaction that is rolled back.")
                      : t("Analyze: Explain also runs the statement, for the actual times and row counts. Only SELECT statements are analyzed on MySQL / MariaDB.")
                  }
                >
                  <Gauge size={14} /> <span className="tb-label">{t("Analyze")}</span>
                </button>
              )}
              <button
                className="btn btn-ghost"
                onClick={() => editor.current?.format()}
                onContextMenu={formatMenu}
                title={t("Format the SQL, or the selection ({shortcut}). Right-click: keyword case", { shortcut: "Shift+Alt+F" })}
              >
                <WandSparkles size={14} /> <span className="tb-label">{t("Format")}</span>
              </button>
            </div>
            <div className="sep" />
            {tab.connId && (
              <>
                <TxControls connId={tab.connId} connName={connection?.name ?? ""} mode={tab.txMode ?? "auto"} onMode={(txMode) => p.onUpdate(tab.id, { txMode })} />
                <div className="sep" />
              </>
            )}
            <div className="tb-group tb-pickers" role="group" aria-label={t("Connection")}>
              <select
                className="select"
                value={tab.connId ?? ""}
                aria-label={t("Connection")}
                title={t("Connection")}
                onChange={(e) => {
                  const c = p.connections.find((x) => x.id === e.target.value);
                  p.onUpdate(tab.id, { connId: c?.id ?? null, namespace: c?.database ?? null, title: c?.name ?? "Console" });
                }}
              >
                <option value="">{t("— no connection —")}</option>
                {p.connections.filter((c) => isSql(c.kind)).map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.name}
                  </option>
                ))}
              </select>
              {state?.info && state.info.namespaces.length > 1 && (
                <select className="select" value={tab.namespace ?? ""} aria-label={t("Schema")} title={t("Schema")} onChange={(e) => p.onUpdate(tab.id, { namespace: e.target.value || null })}>
                  <option value="">{t("— schema —")}</option>
                  {state.info.namespaces.map((n) => (
                    <option key={n} value={n}>
                      {n}
                    </option>
                  ))}
                </select>
              )}
            </div>
            <div className="grow" />
            <div className="tb-group" role="group" aria-label={t("History and favorites")}>
              <button className="btn btn-ghost" onClick={() => setHistoryOpen(true)} title={t("Query history ({shortcut})", { shortcut: "Ctrl+Shift+H" })}>
                <History size={14} /> <span className="tb-label">{t("History")}</span>
              </button>
              <button
                className="btn btn-ghost btn-icon"
                onClick={saveFavorite}
                title={t("Save the query (or the selection) to favorites ({shortcut})", { shortcut: "Ctrl+Shift+S" })}
                aria-label={t("Save to favorites")}
              >
                <StarPlus size={14} />
              </button>
              <button className="btn btn-ghost" onClick={() => setFavoritesOpen(true)} title={t("Favorite queries")}>
                <Star size={14} /> <span className="tb-label">{t("Favorites")}</span>
              </button>
            </div>
          </div>
          <ConsoleFrame
            tabId={tab.id}
            lines={lineCount(tab.sql)}
            connection={connection}
            state={state}
            namespace={tab.namespace}
            run={run}
            editor={
              <SqlEditor
                ref={editor}
                tab={tab}
                kind={connection?.kind ?? null}
                onChange={(sql) => p.onUpdate(tab.id, { sql })}
                onRun={(sql) => p.onRun(tab.id, sql)}
              />
            }
            results={
              <ResultsPanel
                run={run}
                key={tab.id}
                paging={{ onLoadMore: (all) => p.onLoadMore(tab.id, all), onStop: () => p.onStopLoading(tab.id) }}
                editing={tab.connId ? { tabId: tab.id, connId: tab.connId, kind: connection?.kind ?? null, manual: tab.txMode === "manual", onPatch: (i, set) => p.onPatchResult(tab.id, i, set) } : undefined}
                onExplainAgain={
                  run?.sql && tab.connId
                    ? (withAnalyze) => {
                        if (withAnalyze !== analyze) toggleAnalyze();
                        p.onExplain(tab.id, run.sql!, withAnalyze);
                      }
                    : undefined
                }
                canAnalyze={canAnalyze}
              />
            }
          />
        </>
      )}
      </ErrorBoundary>
      {historyOpen && (
        <HistoryPanel
          currentConnId={tab?.connId ?? null}
          onInsert={insertFromHistory}
          onRun={runFromHistory}
          onClose={() => setHistoryOpen(false)}
        />
      )}
      {favoritesOpen && (
        <FavoritesPanel
          connections={p.connections}
          consoleSql={() => (isConsole ? (editor.current?.selectionOrAll() ?? null) : null)}
          onOpen={openFavorite}
          onRun={runFavorite}
          onClose={() => setFavoritesOpen(false)}
        />
      )}
    </main>
  );
}

const ANALYZE_KEY = "rustgrip.explainAnalyze";

function readFlag(key: string) {
  try {
    return localStorage.getItem(key) === "1";
  } catch {
    return false;
  }
}

function writeFlag(key: string, on: boolean) {
  try {
    localStorage.setItem(key, on ? "1" : "0");
  } catch {
    /* ignore */
  }
}

/** The tabs that connect their connection when they open (a console waits for a query). After the
 *  user disconnects, they wait for the Connect button instead of connecting again at once. */
const RECONNECTING_TABS = new Set(["table", "builder", "keys", "collection"]);

function Disconnected({ name, onConnect }: { name: string; onConnect: () => void }) {
  return (
    <div className="results-empty muted">
      <Unplug size={16} /> {t("{name} is disconnected", { name })}
      <button className="btn" onClick={onConnect}>
        <Plug size={13} /> {t("Connect")}
      </button>
    </div>
  );
}

function Welcome(p: { hasConnections: boolean; onNewConsole: () => void; onNewConnection: () => void }) {
  // What to do with no tab open: the actions and their shortcuts, nothing else.
  const rows: [string, string, (() => void)?][] = [
    [t("New connection"), "Ctrl+Shift+N", p.onNewConnection],
    ...(p.hasConnections ? [[t("New console"), "Ctrl+T", p.onNewConsole] as [string, string, () => void]] : []),
    [t("Search everything"), "Ctrl+K"],
    [t("Query history"), "Ctrl+Shift+H"],
    [t("Run"), "Ctrl+Enter"],
    [t("Run all"), "Ctrl+Shift+Enter"],
    [t("Explain"), "Ctrl+Shift+E"],
    [t("Close tab"), "Ctrl+W"],
  ];
  return (
    <div className="welcome">
      <dl className="welcome-keys">
        {rows.map(([label, keys, run]) => (
          <div key={keys}>
            <dt>
              {run ? (
                <button className="welcome-link" onClick={run}>
                  {label}
                </button>
              ) : (
                label
              )}
            </dt>
            <dd>{keys}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}
