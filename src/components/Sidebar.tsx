import { useEffect, useState, useSyncExternalStore } from "react";
import {
  ArchiveRestore, ChevronDown, ChevronRight, ClipboardCopy, CopyPlus, Database, DatabaseBackup, FileCode, FileJson, Hash, FileSpreadsheet, FileUp, Eye, Folder, FolderInput,
  FolderMinus, FolderOpen, FolderPlus, FolderTree, KeyRound, KeySquare, LoaderCircle, Pencil, Plug, Plus, Eraser, Network, PencilLine, RefreshCw, Search,
  SquareTerminal, SunMoon, Sun, Moon, Table, TableProperties, Grid2x2Plus, Trash2, Unplug, Workflow, X,
} from "lucide-react";
import { openMenu, type MenuItem } from "./ContextMenu";
import { confirmDialog, promptDialog } from "./Dialogs";
import { commands } from "../history";
import { dumpSchema, exportTable, importCsv, pickSqlFile } from "../transfer";
import { dropTable, newTable, renameTable, truncateTable } from "./TableOps";
import { compareSchema } from "./SchemaCompare";
import { Diff, GitCompareArrows, Settings } from "lucide-react";
import { Flag } from "./Flag";
import { compareData } from "./DataCompare";
import { api, isSql, KIND_LABEL, errorMessage, quoteIdent, type ColumnInfo, type ConnectionConfig, type TableInfo } from "../api";
import { redisApi, type RedisDb } from "../redis";
import { compactJson, mongoApi, parseJson, type MongoColl, type MongoDb, type MongoIndex } from "../mongo";
import { schema } from "../schema";
import type { ConnState } from "../App";
import { toast } from "./Toasts";
import { DockerIcon, KindIcon } from "./KindIcon";
import { Logo } from "./Logo";
import { LANGS, getLang, setLang, t, tn } from "../i18n";
import { THEMES, getThemePref, onThemeChange, setThemePref } from "../theme";
import { highlightParts } from "../highlight";

/** A name with the part matching the tree filter marked. */
function Hl({ text, query }: { text: string; query: string }) {
  const parts = highlightParts(text, query);
  if (parts.length === 1) return <>{text}</>;
  return (
    <>
      {parts.map((p, i) => (p.match ? <mark key={i} className="hl">{p.text}</mark> : p.text))}
    </>
  );
}

const copyText = (text: string) =>
  navigator.clipboard.writeText(text).then(
    () => toast.success(t("Copied")),
    () => toast.error(t("Clipboard unavailable")),
  );

interface Props {
  connections: ConnectionConfig[];
  folders: string[];
  conn: Record<string, ConnState>;
  onConnect: (id: string) => Promise<unknown>;
  onDisconnect: (id: string) => void;
  /** Opens the connection dialog, prefilled with `preset` (a folder, or a copy of a connection). */
  onNew: (preset?: Partial<ConnectionConfig>) => void;
  onEdit: (c: ConnectionConfig) => void;
  onDelete: (c: ConnectionConfig) => void;
  onFoldersChanged: (folders: string[]) => void;
  onConnectionChanged: (c: ConnectionConfig) => void;
  onReloadConnections: () => void;
  onOpenConsole: (connId: string, namespace?: string | null, sql?: string) => void;
  onOpenTable: (connId: string, namespace: string, table: string, view?: "data" | "structure") => void;
  onTableRenamed: (connId: string, namespace: string, from: string, to: string) => void;
  onTableDropped: (connId: string, namespace: string, table: string) => void;
  onOpenDiagram: (connId: string, namespace: string) => void;
  onOpenBuilder: (connId: string, namespace: string) => void;
  /** Redis: the key browser of a database. */
  onOpenKeys: (connId: string, db: number) => void;
  /** MongoDB: a collection's documents. */
  onOpenCollection: (connId: string, db: string, collection: string) => void;
}

const SYSTEM_SCHEMAS = new Set(["information_schema", "mysql", "performance_schema", "sys", "pg_catalog"]);
/** ClickHouse's own databases. */
const CLICKHOUSE_SYSTEM = new Set(["system", "information_schema", "INFORMATION_SCHEMA"]);

// Collapsed folders are remembered across restarts.
const CLOSED_KEY = "rustgrip.closedFolders";
function loadClosed(): Set<string> {
  try {
    return new Set(JSON.parse(localStorage.getItem(CLOSED_KEY) ?? "[]"));
  } catch {
    return new Set();
  }
}

/** Drop target under the pointer: a folder name, "" for the top level, undefined for none. */
function dropTargetAt(x: number, y: number): string | undefined {
  const el = document.elementFromPoint(x, y)?.closest<HTMLElement>("[data-drop]");
  return el ? (el.dataset.drop ?? "") : undefined;
}

export function Sidebar(p: Props) {
  const [filter, setFilter] = useState("");
  const [closed, setClosed] = useState(loadClosed);
  const themePref = useSyncExternalStore(onThemeChange, getThemePref);
  const [drag, setDrag] = useState<{ c: ConnectionConfig; x: number; y: number; over?: string } | null>(null);
  const f = filter.trim().toLowerCase();
  const matches = (c: ConnectionConfig) => !f || c.name.toLowerCase().includes(f) || (c.folder ?? "").toLowerCase().includes(f) || p.conn[c.id]?.status === "connected";
  const visible = p.connections.filter(matches);
  // Folders known to the store, plus any a connection names (older files, or a race).
  const folders = [...p.folders, ...p.connections.map((c) => c.folder).filter((x): x is string => !!x && !p.folders.includes(x))].filter(
    (x, i, all) => all.indexOf(x) === i,
  );

  const toggleFolder = (name: string) =>
    setClosed((s) => {
      const next = new Set(s);
      if (!next.delete(name)) next.add(name);
      localStorage.setItem(CLOSED_KEY, JSON.stringify([...next]));
      return next;
    });

  const refresh = async () => {
    p.onFoldersChanged(await api.listFolders());
    p.onReloadConnections();
  };

  const newFolder = async () => {
    const name = await promptDialog({ title: t("New folder"), label: t("Folder name (e.g. the project)"), confirmLabel: t("Create") });
    if (!name?.trim()) return;
    try {
      await api.addFolder(name);
      p.onFoldersChanged(await api.listFolders());
    } catch (e) {
      toast.error(errorMessage(e));
    }
  };

  const renameFolder = async (from: string) => {
    const to = await promptDialog({ title: t("Rename folder"), label: t("New name"), initial: from, confirmLabel: t("Rename") });
    if (!to?.trim() || to.trim() === from) return;
    try {
      await api.renameFolder(from, to);
      await refresh();
    } catch (e) {
      toast.error(errorMessage(e));
    }
  };

  const deleteFolder = async (name: string) => {
    const n = p.connections.filter((c) => c.folder === name).length;
    if (n) {
      const ok = await confirmDialog({
        title: t("Delete folder"),
        message: tn(n, "Delete the folder “{name}”? Its connection stays, at the top level.", "Delete the folder “{name}”? Its {n} connections stay, at the top level.", {
          name,
        }),
        confirmLabel: t("Delete folder"),
      });
      if (!ok) return;
    }
    try {
      await api.deleteFolder(name);
      await refresh();
    } catch (e) {
      toast.error(errorMessage(e));
    }
  };

  const move = async (c: ConnectionConfig, folder: string | null) => {
    if ((c.folder ?? null) === folder) return;
    try {
      p.onConnectionChanged(await api.moveConnection(c.id, folder));
      if (folder && !p.folders.includes(folder)) p.onFoldersChanged(await api.listFolders());
    } catch (e) {
      toast.error(errorMessage(e));
    }
  };

  const moveToNewFolder = async (c: ConnectionConfig) => {
    const name = await promptDialog({ title: t("New folder"), label: t("Folder name (e.g. the project)"), confirmLabel: t("Move") });
    if (name?.trim()) await move(c, name.trim());
  };

  /** Pointer-driven drag (HTML5 drag and drop doesn't reach the WebView on Windows). */
  const startDrag = (e: React.PointerEvent, c: ConnectionConfig) => {
    if (e.button !== 0 || (e.target as HTMLElement).closest("button")) return;
    const x0 = e.clientX;
    const y0 = e.clientY;
    let dragging = false;
    const onMove = (ev: PointerEvent) => {
      if (!dragging && Math.hypot(ev.clientX - x0, ev.clientY - y0) < 6) return;
      dragging = true;
      setDrag({ c, x: ev.clientX, y: ev.clientY, over: dropTargetAt(ev.clientX, ev.clientY) });
    };
    const onUp = (ev: PointerEvent) => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      if (!dragging) return;
      setDrag(null);
      // The click that ends a drag must not toggle the row.
      window.addEventListener("click", (ce) => ce.stopPropagation(), { capture: true, once: true });
      const target = dropTargetAt(ev.clientX, ev.clientY);
      if (target !== undefined) move(c, target || null);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  };

  const folderMenu = (c: ConnectionConfig): MenuItem[] => [
    ...folders.filter((x) => x !== c.folder).map((x) => ({ label: t("Move to “{folder}”", { folder: x }), icon: <FolderInput size={13} />, run: () => move(c, x) })),
    { label: t("Move to a new folder…"), icon: <FolderPlus size={13} />, run: () => moveToNewFolder(c) },
    ...(c.folder ? [{ label: t("Remove from folder"), icon: <FolderMinus size={13} />, run: () => move(c, null) }] : []),
  ];

  const langMenu = (e: React.MouseEvent) =>
    openMenu(
      e,
      LANGS.map((l) => ({ label: l.label, icon: <Flag lang={l.id} />, checked: getLang() === l.id, run: () => setLang(l.id) })),
    );

  const themeMenu = (e: React.MouseEvent) =>
    openMenu(
      e,
      THEMES.map((th) => ({ label: `${getThemePref() === th.id ? "✓ " : "    "}${t(th.label)}`, run: () => setThemePref(th.id) })),
    );

  const node = (c: ConnectionConfig) => (
    <ConnectionNode
      key={c.id}
      c={c}
      state={p.conn[c.id]}
      filter={f}
      dragging={drag?.c.id === c.id}
      onPointerDown={(e) => startDrag(e, c)}
      folderMenu={folderMenu(c)}
      {...p}
    />
  );
  const loose = visible.filter((c) => !c.folder);

  return (
    <aside className="sidebar">
      <div className="sidebar-head">
        <div className="brand">
          <Logo size={18} />
          RustGrip
        </div>
        <div className="head-actions">
          <button className="icon-btn" title={t("Search everything (Ctrl+K)")} aria-label={t("Search everything (Ctrl+K)")} onClick={() => commands.emit("palette:open")}>
            <Search size={15} />
          </button>
          <span className="head-sep" />
          <button className="icon-btn head-lang" title={t("Language")} aria-label={t("Language")} onClick={langMenu}>
            <Flag lang={getLang()} size={18} />
          </button>
          <button className="icon-btn" title={`${t("Theme")}: ${t(THEMES.find((x) => x.id === themePref)?.label ?? "System")}`} aria-label={t("Theme")} onClick={themeMenu}>
            {themePref === "light" ? <Sun size={15} /> : themePref === "dark" ? <Moon size={15} /> : <SunMoon size={15} />}
          </button>
          <button className="icon-btn" title={t("Settings ({shortcut})", { shortcut: "Ctrl+," })} aria-label={t("Settings")} onClick={() => commands.emit("settings:open")}>
            <Settings size={15} />
          </button>
        </div>
      </div>
      <div className="sidebar-actions">
        <button className="btn sidebar-new" title={t("New connection (Ctrl+Shift+N)")} onClick={() => p.onNew()}>
          <Plus size={14} /> {t("New connection")}
        </button>
        <button className="btn btn-icon" title={t("New folder")} aria-label={t("New folder")} onClick={newFolder}>
          <FolderPlus size={14} />
        </button>
      </div>
      <div className="search">
        <Search size={14} />
        <input placeholder={t("Filter connections & tables")} aria-label={t("Filter connections & tables")} value={filter} onChange={(e) => setFilter(e.target.value)} />
        {filter && (
          <button className="icon-btn search-clear" title={t("Clear the filter")} aria-label={t("Clear the filter")} onClick={() => setFilter("")}>
            <X size={13} />
          </button>
        )}
      </div>
      <div
        className={`tree ${drag?.over === "" ? "drop-over" : ""}`}
        data-drop=""
        onContextMenu={(e) =>
          e.target === e.currentTarget &&
          openMenu(e, [
            { label: t("New connection"), hint: "Ctrl+Shift+N", icon: <Plus size={13} />, run: () => p.onNew() },
            { label: t("New folder…"), icon: <FolderPlus size={13} />, run: newFolder },
          ])
        }
      >
        {folders.map((name) => {
          const inside = visible.filter((c) => c.folder === name);
          if (f && !inside.length) return null;
          const open = !!f || !closed.has(name);
          return (
            <div key={`folder:${name}`} className="node">
              <div
                className={`row row-folder ${drag?.over === name ? "drop-over" : ""}`}
                data-drop={name}
                onClick={() => toggleFolder(name)}
                onContextMenu={(e) =>
                  openMenu(e, [
                    { label: t("New connection in this folder"), icon: <Plus size={13} />, run: () => p.onNew({ folder: name }) },
                    "-",
                    { label: t("Rename…"), icon: <PencilLine size={13} />, run: () => renameFolder(name) },
                    { label: t("Delete folder"), icon: <Trash2 size={13} />, danger: true, run: () => deleteFolder(name) },
                  ])
                }
              >
                <Chevron open={open} />
                {open ? <FolderOpen size={14} className="ic-folder" /> : <Folder size={14} className="ic-folder" />}
                <span className="label">
                  <Hl text={name} query={f} />
                </span>
                <span className="count">{inside.length}</span>
                <span className="row-actions" onClick={(e) => e.stopPropagation()}>
                  <button className="icon-btn" title={t("New connection in this folder")} aria-label={t("New connection in this folder")} onClick={() => p.onNew({ folder: name })}>
                    <Plus size={14} />
                  </button>
                  <button className="icon-btn" title={t("Rename folder")} aria-label={t("Rename folder")} onClick={() => renameFolder(name)}>
                    <PencilLine size={13} />
                  </button>
                  <button className="icon-btn danger" title={t("Delete folder")} aria-label={t("Delete folder")} onClick={() => deleteFolder(name)}>
                    <Trash2 size={13} />
                  </button>
                </span>
              </div>
              {open && (
                <div className="children" data-drop={name}>
                  {inside.map(node)}
                  {!inside.length && <div className="row dim small">{t("Empty: drag connections here")}</div>}
                </div>
              )}
            </div>
          );
        })}
        {loose.map(node)}
        {p.connections.length === 0 && (
          <div className="empty-side">
            <Database size={28} strokeWidth={1.5} />
            <p>{t("No connections yet")}</p>
            <button className="btn btn-primary" onClick={() => p.onNew()}>
              <Plus size={14} /> {t("New connection")}
            </button>
          </div>
        )}
      </div>
      {drag && (
        <div className="drag-ghost" style={{ left: drag.x + 12, top: drag.y + 8 }}>
          <KindIcon kind={drag.c.kind} /> {drag.c.name}
          <span className="muted small">
            {" "}
            →{" "}
            {drag.over === undefined
              ? "…"
              : drag.over
                ? drag.over
                : t("top level")}
          </span>
        </div>
      )}
    </aside>
  );
}

function ConnectionNode({
  c, state, filter, dragging, onPointerDown, folderMenu, ...p
}: Props & {
  c: ConnectionConfig;
  state?: ConnState;
  filter: string;
  dragging: boolean;
  onPointerDown: (e: React.PointerEvent) => void;
  folderMenu: MenuItem[];
}) {
  const [open, setOpen] = useState(false);
  // Bumped by "Refresh" on a Redis or MongoDB connection: its databases are read again.
  const [redisRefresh, setRedisRefresh] = useState(0);
  const redis = c.kind === "redis";
  const mongo = c.kind === "mongo";
  const clickhouse = c.kind === "clickhouse";
  const sql = isSql(c.kind);
  const status = state?.status ?? "idle";
  const namespaces = state?.info?.namespaces ?? [];
  const sorted = [...namespaces].sort((a, b) => Number(SYSTEM_SCHEMAS.has(a)) - Number(SYSTEM_SCHEMAS.has(b)));

  const toggle = async () => {
    if (!open && status !== "connected") {
      setOpen(true);
      await p.onConnect(c.id);
    } else setOpen(!open);
  };

  // Same server, another account / database: start from this connection.
  const duplicate = () => {
    const { id: _id, dockerContainer: _d, ...rest } = c;
    p.onNew({ ...rest, name: t("{name} (copy)", { name: c.name }) });
  };

  const where = c.kind === "sqlite" && c.sqliteSsh && c.ssh
    ? `${c.ssh.user ? `${c.ssh.user}@` : ""}${c.ssh.host}:${c.filePath ?? ""}`
    : c.kind === "sqlite" ? (c.filePath ?? "") : c.uri ? c.uri : `${c.user ? `${c.user}@` : ""}${c.host}:${c.port}${c.database ? `/${c.database}` : ""}`;

  return (
    <div className="node">
      <div
        className={`row row-conn ${dragging ? "dragging" : ""}`}
        onClick={toggle}
        onPointerDown={onPointerDown}
        onDoubleClick={() => !clickhouse && p.onOpenConsole(c.id)}
        onContextMenu={(e) =>
          openMenu(e, [
            !clickhouse && { label: t("New console"), icon: <SquareTerminal size={13} />, run: () => p.onOpenConsole(c.id) },
            redis && { label: t("Browse keys"), icon: <KeySquare size={13} />, run: () => p.onOpenKeys(c.id, Number(c.database) || 0) },
            sql && {
              label: t("Open SQL file…"),
              icon: <FileCode size={13} />,
              run: async () => {
                const f = await pickSqlFile();
                if (f) p.onOpenConsole(c.id, null, f.text);
              },
            },
            "-",
            status === "connected"
              ? { label: t("Disconnect"), icon: <Unplug size={13} />, run: () => p.onDisconnect(c.id) }
              : { label: t("Connect"), icon: <Plug size={13} />, run: () => p.onConnect(c.id) },
            status === "connected" && !sql && !clickhouse && {
              label: t("Refresh"),
              icon: <RefreshCw size={13} />,
              run: () => {
                setOpen(true);
                setRedisRefresh((n) => n + 1);
              },
            },
            status === "connected" && (sql || clickhouse) && {
              label: clickhouse ? t("Refresh") : t("Refresh schema"),
              icon: <RefreshCw size={13} />,
              run: async () => {
                schema.clear(c.id);
                await p.onDisconnect(c.id);
                await p.onConnect(c.id);
              },
            },
            "-",
            { label: t("Edit connection"), icon: <Pencil size={13} />, run: () => p.onEdit(c) },
            { label: t("Duplicate (other user / database)…"), icon: <CopyPlus size={13} />, run: duplicate },
            { label: t("Copy name"), icon: <ClipboardCopy size={13} />, run: () => copyText(c.name) },
            "-",
            ...folderMenu,
            "-",
            { label: t("Delete connection"), icon: <Trash2 size={13} />, danger: true, run: () => p.onDelete(c) },
          ])
        }
      >
        <Chevron open={open} />
        <span className="conn-color" style={{ background: c.color || "var(--accent)" }} />
        <KindIcon kind={c.kind} />
        <span className="label" title={`${KIND_LABEL[c.kind]}${c.ssh ? ` ${t("via SSH")}` : ""}\n${where}`}>
          <Hl text={c.name} query={filter} />
        </span>
        {c.ssh && <span className="badge">SSH</span>}
        {c.dockerContainer && (
          <span className="badge-icon" title={`Docker · ${c.dockerContainer}`}>
            <DockerIcon size={16} />
          </span>
        )}
        {status === "connecting" && <LoaderCircle size={13} className="spin muted" />}
        {status === "connected" && <span className="dot-ok" title={state?.info?.version} />}
        {status === "error" && <span className="dot-err" title={state?.error} />}
        <span className="row-actions" onClick={(e) => e.stopPropagation()}>
          {!clickhouse && (
            <button className="icon-btn" title={t("New console")} aria-label={t("New console")} onClick={() => p.onOpenConsole(c.id)}>
              <SquareTerminal size={14} />
            </button>
          )}
          <button className="icon-btn" title={t("Edit")} aria-label={t("Edit")} onClick={() => p.onEdit(c)}>
            <Pencil size={14} />
          </button>
          {status === "connected" ? (
            <button className="icon-btn" title={t("Disconnect")} aria-label={t("Disconnect")} onClick={() => p.onDisconnect(c.id)}>
              <Unplug size={14} />
            </button>
          ) : (
            <button className="icon-btn" title={t("Connect")} aria-label={t("Connect")} onClick={() => p.onConnect(c.id)}>
              <Plug size={14} />
            </button>
          )}
          <button className="icon-btn danger" title={t("Delete")} aria-label={t("Delete")} onClick={() => p.onDelete(c)}>
            <Trash2 size={14} />
          </button>
        </span>
      </div>
      {open && status === "connected" && redis && (
        <div className="children">
          <RedisDatabases c={c} refresh={redisRefresh} onOpenKeys={p.onOpenKeys} onOpenConsole={p.onOpenConsole} />
        </div>
      )}
      {open && status === "connected" && mongo && (
        <div className="children">
          <MongoDatabases c={c} refresh={redisRefresh} onOpenCollection={p.onOpenCollection} onOpenConsole={p.onOpenConsole} />
        </div>
      )}
      {open && status === "connected" && clickhouse && (
        <div className="children">
          {namespaces
            .filter((ns) => !filter || ns.toLowerCase().includes(filter))
            .sort((a, b) => Number(CLICKHOUSE_SYSTEM.has(a)) - Number(CLICKHOUSE_SYSTEM.has(b)) || a.localeCompare(b))
            .map((ns) => (
              <div key={ns} className={`row ${CLICKHOUSE_SYSTEM.has(ns) ? "dim" : ""}`} title={ns}>
                <span style={{ width: 14, flexShrink: 0 }} />
                <Database size={14} className="muted" />
                <span className="label">
                  <Hl text={ns} query={filter} />
                </span>
              </div>
            ))}
        </div>
      )}
      {open && status === "connected" && sql && (
        <div className="children">
          {sorted.map((ns) => (
            <NamespaceNode
              key={ns}
              c={c}
              ns={ns}
              system={SYSTEM_SCHEMAS.has(ns)}
              defaultOpen={sorted.length === 1 || ns === c.database}
              filter={filter}
              onOpenConsole={p.onOpenConsole}
              onOpenTable={p.onOpenTable}
              onTableRenamed={p.onTableRenamed}
              onTableDropped={p.onTableDropped}
              onOpenDiagram={p.onOpenDiagram}
              onOpenBuilder={p.onOpenBuilder}
            />
          ))}
        </div>
      )}
      {open && status === "error" && <div className="children error-line">{state?.error}</div>}
    </div>
  );
}


/** A Redis connection's databases with their key counts (INFO keyspace); a click opens the key browser. */
function RedisDatabases({ c, refresh, onOpenKeys, onOpenConsole }: { c: ConnectionConfig; refresh: number; onOpenKeys: Props["onOpenKeys"]; onOpenConsole: Props["onOpenConsole"] }) {
  const [dbs, setDbs] = useState<RedisDb[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    setError(null);
    redisApi.databases(c.id).then(setDbs, (e) => setError(errorMessage(e)));
  }, [c.id, refresh]);
  if (error) return <div className="error-line">{error}</div>;
  if (!dbs)
    return (
      <div className="row dim">
        <LoaderCircle size={13} className="spin" /> {t("Loading…")}
      </div>
    );
  return (
    <>
      {dbs.map((d) => (
        <div
          key={d.index}
          className={`row ${d.keys ? "" : "dim"}`}
          onClick={() => onOpenKeys(c.id, d.index)}
          title={tn(d.keys, "{n} key", "{n} keys") + (d.expires ? ` · ${t("{n} with a TTL", { n: d.expires })}` : "")}
          onContextMenu={(e) =>
            openMenu(e, [
              { label: t("Browse keys"), icon: <KeySquare size={13} />, run: () => onOpenKeys(c.id, d.index) },
              { label: t("New console"), icon: <SquareTerminal size={13} />, run: () => onOpenConsole(c.id, String(d.index)) },
            ])
          }
        >
          <span style={{ width: 14, flexShrink: 0 }} />
          <Database size={14} className="muted" />
          <span className="label">db{d.index}</span>
          {d.keys > 0 && <span className="count">{d.keys.toLocaleString()}</span>}
          <span className="row-actions" onClick={(e) => e.stopPropagation()}>
            <button className="icon-btn" title={t("New console")} aria-label={t("New console")} onClick={() => onOpenConsole(c.id, String(d.index))}>
              <SquareTerminal size={13} />
            </button>
          </span>
        </div>
      ))}
    </>
  );
}

/** A MongoDB connection's databases; each opens on its collections (with their estimated document
 *  counts), each collection on its indexes. A click on a collection opens its documents. */
function MongoDatabases({
  c,
  refresh,
  onOpenCollection,
  onOpenConsole,
}: {
  c: ConnectionConfig;
  refresh: number;
  onOpenCollection: Props["onOpenCollection"];
  onOpenConsole: Props["onOpenConsole"];
}) {
  const [dbs, setDbs] = useState<MongoDb[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    setError(null);
    mongoApi.databases(c.id).then(setDbs, (e) => setError(errorMessage(e)));
  }, [c.id, refresh]);
  if (error) return <div className="error-line">{error}</div>;
  if (!dbs)
    return (
      <div className="row dim">
        <LoaderCircle size={13} className="spin" /> {t("Loading…")}
      </div>
    );
  const system = new Set(["admin", "config", "local"]);
  const sorted = [...dbs].sort((a, b) => Number(system.has(a.name)) - Number(system.has(b.name)));
  return (
    <>
      {sorted.map((d) => (
        <MongoDbNode
          key={d.name}
          c={c}
          db={d}
          refresh={refresh}
          system={system.has(d.name)}
          defaultOpen={d.name === c.database || sorted.filter((x) => !system.has(x.name)).length === 1}
          onOpenCollection={onOpenCollection}
          onOpenConsole={onOpenConsole}
        />
      ))}
    </>
  );
}

function MongoDbNode(p: {
  c: ConnectionConfig;
  db: MongoDb;
  refresh: number;
  system: boolean;
  defaultOpen: boolean;
  onOpenCollection: Props["onOpenCollection"];
  onOpenConsole: Props["onOpenConsole"];
}) {
  const [open, setOpen] = useState(p.defaultOpen && !p.system);
  const [colls, setColls] = useState<MongoColl[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [bump, setBump] = useState(0);
  useEffect(() => {
    if (!open) return;
    setError(null);
    mongoApi.collections(p.c.id, p.db.name).then(setColls, (e) => setError(errorMessage(e)));
  }, [open, p.c.id, p.db.name, p.refresh, bump]);
  return (
    <div className="node">
      <div
        className={`row ${p.system ? "dim" : ""}`}
        onClick={() => setOpen(!open)}
        onContextMenu={(e) =>
          openMenu(e, [
            { label: t("New console"), icon: <SquareTerminal size={13} />, run: () => p.onOpenConsole(p.c.id, p.db.name) },
            { label: t("Refresh"), icon: <RefreshCw size={13} />, run: () => (setOpen(true), setBump((n) => n + 1)) },
            { label: t("Copy name"), icon: <ClipboardCopy size={13} />, run: () => copyText(p.db.name) },
          ])
        }
      >
        <Chevron open={open} />
        <Database size={14} className="muted" />
        <span className="label">{p.db.name}</span>
        <span className="row-actions" onClick={(e) => e.stopPropagation()}>
          <button className="icon-btn" title={t("New console")} aria-label={t("New console")} onClick={() => p.onOpenConsole(p.c.id, p.db.name)}>
            <SquareTerminal size={13} />
          </button>
        </span>
      </div>
      {open && (
        <div className="children">
          {error && <div className="error-line">{error}</div>}
          {!colls && !error && (
            <div className="row dim">
              <LoaderCircle size={13} className="spin" /> {t("Loading…")}
            </div>
          )}
          {colls?.length === 0 && <div className="row dim">{t("No collections")}</div>}
          {colls?.map((coll) => (
            <MongoCollNode key={coll.name} c={p.c} db={p.db.name} coll={coll} onOpenCollection={p.onOpenCollection} onOpenConsole={p.onOpenConsole} />
          ))}
        </div>
      )}
    </div>
  );
}

function MongoCollNode({
  c,
  db,
  coll,
  onOpenCollection,
  onOpenConsole,
}: {
  c: ConnectionConfig;
  db: string;
  coll: MongoColl;
  onOpenCollection: Props["onOpenCollection"];
  onOpenConsole: Props["onOpenConsole"];
}) {
  const [open, setOpen] = useState(false);
  const [indexes, setIndexes] = useState<MongoIndex[] | null>(null);
  useEffect(() => {
    if (open) mongoApi.indexes(c.id, db, coll.name).then(setIndexes, (e) => toast.error(errorMessage(e)));
  }, [open, c.id, db, coll.name]);
  const view = coll.kind === "view";
  const ref = /^[A-Za-z_][\w]*$/.test(coll.name) ? `db.${coll.name}` : `db.getCollection(${JSON.stringify(coll.name)})`;
  return (
    <div className="node">
      <div
        className="row"
        onClick={() => onOpenCollection(c.id, db, coll.name)}
        title={view ? t("View") : coll.kind === "timeseries" ? t("Time series collection") : undefined}
        onContextMenu={(e) =>
          openMenu(e, [
            { label: t("Open documents"), icon: <FileJson size={13} />, run: () => onOpenCollection(c.id, db, coll.name) },
            { label: t("New console"), icon: <SquareTerminal size={13} />, run: () => onOpenConsole(c.id, db, `${ref}.find({})`) },
            { label: t("Copy name"), icon: <ClipboardCopy size={13} />, run: () => copyText(coll.name) },
          ])
        }
      >
        <span
          onClick={(e) => {
            e.stopPropagation();
            setOpen(!open);
          }}
        >
          <Chevron open={open} />
        </span>
        {view ? <Eye size={14} className="ic-view" /> : <FileJson size={14} className="ic-collection" />}
        <span className="label">{coll.name}</span>
        {coll.count !== null && <span className="count">{coll.count.toLocaleString()}</span>}
      </div>
      {open && (
        <div className="children">
          {!indexes && (
            <div className="row dim">
              <LoaderCircle size={13} className="spin" /> {t("Loading…")}
            </div>
          )}
          {indexes?.length === 0 && <div className="row dim">{t("No indexes")}</div>}
          {indexes?.map((ix) => {
            let keys = "";
            try {
              const n = parseJson(ix.spec);
              const k = n.t === "obj" ? n.e.find(([x]) => x === "key")?.[1] : undefined;
              keys = k ? compactJson(k) : "";
            } catch {
              /* shown without its keys */
            }
            return (
              <div key={ix.name} className="row" title={ix.spec}>
                <span style={{ width: 14, flexShrink: 0 }} />
                <Hash size={12} className="muted" />
                <span className="label">{ix.name}</span>
                <span className="type">{keys}</span>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

function NamespaceNode(props: {
  c: ConnectionConfig;
  ns: string;
  system: boolean;
  defaultOpen: boolean;
  filter: string;
  onOpenConsole: Props["onOpenConsole"];
  onOpenTable: Props["onOpenTable"];
  onTableRenamed: Props["onTableRenamed"];
  onTableDropped: Props["onTableDropped"];
  onOpenDiagram: Props["onOpenDiagram"];
  onOpenBuilder: Props["onOpenBuilder"];
}) {
  const { c, ns, filter } = props;
  const [open, setOpen] = useState(props.defaultOpen);
  const [tables, setTables] = useState<TableInfo[] | null>(null);
  const [loading, setLoading] = useState(false);

  const load = async (refresh = false) => {
    setLoading(true);
    try {
      setTables(await schema.tables(c.id, ns, refresh));
    } catch (e) {
      toast.error(errorMessage(e));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    if (open && !tables) load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  // Table created / dropped / renamed somewhere: reload the list.
  useEffect(
    () =>
      schema.onTablesChanged((connId, n) => {
        if (connId === c.id && n === ns) {
          setOpen(true);
          load(true);
        }
      }),
    [c.id, ns], // eslint-disable-line react-hooks/exhaustive-deps
  );

  const create = () => newTable({ connId: c.id, kind: c.kind, namespace: ns }, (name) => props.onOpenTable(c.id, ns, name, "structure"));

  const shown = tables?.filter((t) => !filter || t.name.toLowerCase().includes(filter));
  if (filter && tables && !shown?.length) return null;

  return (
    <div className="node">
      <div
        className={`row ${props.system ? "dim" : ""}`}
        onClick={() => setOpen(!open)}
        onContextMenu={(e) =>
          openMenu(e, [
            { label: t("New table…"), icon: <Grid2x2Plus size={13} />, run: create },
            { label: t("ER diagram"), icon: <Network size={13} />, run: () => props.onOpenDiagram(c.id, ns) },
            { label: t("Query builder"), icon: <Workflow size={13} />, run: () => props.onOpenBuilder(c.id, ns) },
            { label: t("Compare schema with…"), icon: <GitCompareArrows size={13} />, run: () => compareSchema({ connId: c.id, namespace: ns }) },
            { label: t("Compare data with…"), icon: <Diff size={13} />, run: () => compareData({ connId: c.id, namespace: ns }) },
            { label: t("New console here"), icon: <SquareTerminal size={13} />, run: () => props.onOpenConsole(c.id, ns) },
            {
              label: t("Refresh"),
              icon: <RefreshCw size={13} />,
              run: () => {
                setOpen(true);
                load(true);
              },
            },
            { label: t("Copy name"), icon: <ClipboardCopy size={13} />, run: () => copyText(ns) },
            "-",
            { label: t("Dump to SQL file (structure + data)…"), icon: <DatabaseBackup size={13} />, run: () => dumpSchema(c.id, ns, true) },
            { label: t("Dump structure only…"), icon: <ArchiveRestore size={13} />, run: () => dumpSchema(c.id, ns, false) },
          ])
        }
      >
        <Chevron open={open} />
        <FolderTree size={14} className="muted" />
        <span className="label">{ns}</span>
        {tables && <span className="count">{tables.length}</span>}
        {loading && <LoaderCircle size={13} className="spin muted" />}
        <span className="row-actions" onClick={(e) => e.stopPropagation()}>
          <button className="icon-btn" title={t("ER diagram")} aria-label={t("ER diagram")} onClick={() => props.onOpenDiagram(c.id, ns)}>
            <Network size={14} />
          </button>
          <button className="icon-btn" title={t("Query builder")} aria-label={t("Query builder")} onClick={() => props.onOpenBuilder(c.id, ns)}>
            <Workflow size={14} />
          </button>
          <button className="icon-btn" title={t("New table")} aria-label={t("New table")} onClick={create}>
            <Grid2x2Plus size={14} />
          </button>
          <button className="icon-btn" title={t("New console here")} aria-label={t("New console here")} onClick={() => props.onOpenConsole(c.id, ns)}>
            <SquareTerminal size={14} />
          </button>
          <button className="icon-btn" title={t("Refresh")} aria-label={t("Refresh")} onClick={() => load(true)}>
            <RefreshCw size={13} />
          </button>
        </span>
      </div>
      {open && shown && (
        <div className="children">
          {shown.map((t) => (
            <TableNode
              key={t.name}
              c={c}
              ns={ns}
              filter={filter}
              t={t}
              onOpenConsole={props.onOpenConsole}
              onOpenTable={props.onOpenTable}
              onTableRenamed={props.onTableRenamed}
              onTableDropped={props.onTableDropped}
            />
          ))}
          {shown.length === 0 && <div className="row dim">{t("No tables")}</div>}
        </div>
      )}
    </div>
  );
}

function TableNode({ c, ns, filter, t: tb, onOpenConsole, onOpenTable, onTableRenamed, onTableDropped }: {
  c: ConnectionConfig;
  ns: string;
  filter: string;
  t: TableInfo;
  onOpenConsole: Props["onOpenConsole"];
  onOpenTable: Props["onOpenTable"];
  onTableRenamed: Props["onTableRenamed"];
  onTableDropped: Props["onTableDropped"];
}) {
  const ref = { connId: c.id, kind: c.kind, namespace: ns, table: tb.name };
  const [open, setOpen] = useState(false);
  const [cols, setCols] = useState<ColumnInfo[] | null>(null);

  useEffect(() => {
    if (open && !cols) schema.columns(c.id, ns, tb.name).then(setCols, (e) => toast.error(errorMessage(e)));
  }, [open, cols, c.id, ns, tb.name]);

  // Refresh the column list after a structure change made elsewhere.
  useEffect(
    () =>
      schema.onInvalidate((connId, n, table) => {
        if (connId === c.id && n === ns && table === tb.name) setCols(null);
      }),
    [c.id, ns, tb.name],
  );

  const query = () => {
    // Warm the column cache so autocompletion knows this table right away.
    schema.columns(c.id, ns, tb.name).catch(() => {});
    onOpenConsole(c.id, ns, `SELECT *\nFROM ${quoteIdent(c.kind, tb.name)}\nLIMIT 500;`);
  };

  return (
    <div className="node">
      <div
        className="row"
        onClick={() => onOpenTable(c.id, ns, tb.name)}
        title={t("Open data")}
        onContextMenu={(e) =>
          openMenu(e, [
            { label: t("Open data"), icon: <Table size={13} />, run: () => onOpenTable(c.id, ns, tb.name) },
            { label: t("Edit structure"), icon: <TableProperties size={13} />, run: () => onOpenTable(c.id, ns, tb.name, "structure") },
            { label: t("Query in console"), icon: <SquareTerminal size={13} />, run: query },
            tb.kind === "table" && { label: t("Compare data with…"), icon: <Diff size={13} />, run: () => compareData({ connId: c.id, namespace: ns, table: tb.name }) },
            "-",
            { label: t("Copy name"), icon: <ClipboardCopy size={13} />, run: () => copyText(tb.name) },
            { label: t("Copy SELECT"), icon: <ClipboardCopy size={13} />, run: () => copyText(`SELECT * FROM ${quoteIdent(c.kind, tb.name)}`) },
            "-",
            { label: t("Export as {format}…", { format: "CSV" }), icon: <FileSpreadsheet size={13} />, run: () => exportTable(c.id, ns, tb.name, "csv") },
            {
              label: t("Export as {format}…", { format: t("CSV (safe for Excel)") }),
              icon: <FileSpreadsheet size={13} />,
              run: () => exportTable(c.id, ns, tb.name, "csv", null, true),
            },
            { label: t("Export as {format}…", { format: "SQL INSERTs" }), icon: <FileCode size={13} />, run: () => exportTable(c.id, ns, tb.name, "sql") },
            { label: t("Export as {format}…", { format: "Excel (.xlsx)" }), icon: <FileSpreadsheet size={13} />, run: () => exportTable(c.id, ns, tb.name, "xlsx") },
            { label: t("Import CSV…"), icon: <FileUp size={13} />, run: () => importCsv({ connId: c.id, namespace: ns, table: tb.name }) },
            "-",
            {
              label: t("Refresh columns"),
              icon: <RefreshCw size={13} />,
              run: () => {
                schema.invalidate(c.id, ns, tb.name);
                setOpen(true);
              },
            },
            "-",
            tb.kind === "table" && {
              label: t("Rename…"),
              icon: <PencilLine size={13} />,
              run: async () => {
                const to = await renameTable(ref);
                if (to) onTableRenamed(c.id, ns, tb.name, to);
              },
            },
            tb.kind === "table" && { label: t("Empty table…"), icon: <Eraser size={13} />, danger: true, run: () => truncateTable(ref) },
            tb.kind === "table" && {
              label: t("Drop table…"),
              icon: <Trash2 size={13} />,
              danger: true,
              run: async () => {
                if (await dropTable(ref)) onTableDropped(c.id, ns, tb.name);
              },
            },
          ])
        }
      >
        <span
          className="chev-hit"
          onClick={(e) => {
            e.stopPropagation();
            setOpen(!open);
          }}
          title={t("Columns")}
        >
          <Chevron open={open} />
        </span>
        {tb.kind === "view" ? <Eye size={14} className="ic-view" /> : <Table size={14} className="ic-table" />}
        <span className="label">
          <Hl text={tb.name} query={filter} />
        </span>
        <span className="row-actions" onClick={(e) => e.stopPropagation()}>
          <button className="icon-btn" title={t("Edit structure")} aria-label={t("Edit structure")} onClick={() => onOpenTable(c.id, ns, tb.name, "structure")}>
            <TableProperties size={13} />
          </button>
          <button className="icon-btn" title={t("Query in console")} aria-label={t("Query in console")} onClick={query}>
            <SquareTerminal size={13} />
          </button>
        </span>
      </div>
      {open && (
        <div className="children">
          {!cols && <div className="row dim">{t("Loading…")}</div>}
          {cols?.map((col) => (
            <div
              key={col.name}
              className="row row-col"
              title={col.default ? t("default {value}", { value: col.default }) : undefined}
              onDoubleClick={() => onOpenTable(c.id, ns, tb.name, "structure")}
              onContextMenu={(e) =>
                openMenu(e, [
                  { label: t("Copy name"), icon: <ClipboardCopy size={13} />, run: () => copyText(col.name) },
                  { label: t("Edit structure"), icon: <TableProperties size={13} />, run: () => onOpenTable(c.id, ns, tb.name, "structure") },
                ])
              }
            >
              <span style={{ width: 14, flexShrink: 0 }} />
              {col.primaryKey ? <KeyRound size={12} className="ic-key" /> : <span className="col-dot" />}
              <span className="label">{col.name}</span>
              <span className="type">
                {col.dataType.toLowerCase()}
                {col.nullable ? "" : ` · ${t("not null")}`}
              </span>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

function Chevron({ open }: { open: boolean }) {
  return open ? <ChevronDown size={14} className="chev" /> : <ChevronRight size={14} className="chev" />;
}
