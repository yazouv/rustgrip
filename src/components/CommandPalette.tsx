import { useEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { ArrowUpCircle, Check, ClipboardCopy, ClipboardPaste, Columns4, Diff, Eye, Gauge, GitCommitVertical, GitCompareArrows, History, KeySquare, ListTree, Plug, Plus, Search, Settings, ShieldAlert, SquareTerminal, Star, StarPlus, SunMoon, Table, TableProperties, TextCursorInput, TextSelect, Undo2, WandSparkles, Workflow, XCircle } from "lucide-react";
import { Flag } from "./Flag";
import { isSql, type ConnectionConfig, type TableInfo } from "../api";
import { consoleConnId } from "../consoleConn";
import type { ConnState, ConsoleTab } from "../App";
import { schema } from "../schema";
import { KindIcon } from "./KindIcon";
import { commands } from "../history";
import { favorites } from "../favorites";
import { LANGS, getLang, setLang, t } from "../i18n";
import { THEMES, getThemePref, setThemePref } from "../theme";
import { KEYWORD_CASES, getKeywordCase, setKeywordCase } from "../formatPrefs";
import { compareSchema } from "./SchemaCompare";
import { defaultTxMode, setDefaultTxMode } from "../transactions";
import { guardsEnabled, setGuardsEnabled } from "../sqlGuards";
import { compareData } from "./DataCompare";
import { gridCommands } from "../gridCommands";
import { FORMAT_LABEL, type CopyFormat } from "../gridFormats";

const SYSTEM_SCHEMAS = new Set(["information_schema", "mysql", "performance_schema", "sys", "pg_catalog"]);

interface Item {
  key: string;
  icon: ReactNode;
  label: string;
  detail?: string;
  group: "Tables" | "Tabs" | "Connections" | "Actions" | "Favorites";
  /** Enter. `alt` is Shift+Enter, `ctrl` is Ctrl+Enter (when they make sense). */
  run: () => void;
  alt?: () => void;
  ctrl?: () => void;
}

interface Props {
  connections: ConnectionConfig[];
  conn: Record<string, ConnState>;
  tabs: ConsoleTab[];
  /** The active tab: its schema is where "Compare schema with…" starts from. */
  activeTab?: string | null;
  onClose: () => void;
  onOpenTable: (connId: string, ns: string, table: string, view?: "data" | "structure") => void;
  onOpenConsole: (connId: string | null, ns?: string | null, sql?: string) => void;
  onSelectTab: (id: string) => void;
  onConnect: (id: string) => void;
  onNewConnection: () => void;
  onHistory: () => void;
  onOpenBuilder: (connId: string, ns: string | null) => void;
  onOpenKeys: (connId: string, db: number) => void;
  onCloseAll: () => void;
  quote: (connId: string, name: string) => string;
}

/** Subsequence match with bonuses for prefixes and word starts; null = no match. */
function score(text: string, q: string): number | null {
  if (!q) return 0;
  const low = text.toLowerCase();
  const idx = low.indexOf(q);
  if (idx === 0) return 1000 - low.length;
  if (idx > 0) return 700 - idx - low.length / 10 + (/[\s_.\-]/.test(low[idx - 1]) ? 100 : 0);
  let ti = 0;
  let s = 300;
  for (const ch of q) {
    const found = low.indexOf(ch, ti);
    if (found < 0) return null;
    s -= found - ti;
    ti = found + 1;
  }
  return s - low.length / 10;
}

export function CommandPalette(p: Props) {
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const [tables, setTables] = useState<{ connId: string; ns: string; t: TableInfo }[]>([]);
  const list = useRef<HTMLDivElement>(null);
  const saved = useSyncExternalStore(favorites.subscribe, favorites.all);

  // Gather the tables of every connected database (cached after the first time).
  useEffect(() => {
    let alive = true;
    const jobs: Promise<void>[] = [];
    const found: { connId: string; ns: string; t: TableInfo }[] = [];
    for (const c of p.connections) {
      const info = p.conn[c.id]?.info;
      if (p.conn[c.id]?.status !== "connected" || !info || !isSql(c.kind)) continue;
      for (const ns of info.namespaces.filter((n) => !SYSTEM_SCHEMAS.has(n)).slice(0, 40)) {
        jobs.push(
          schema.tables(c.id, ns).then(
            (ts) => {
              for (const tb of ts) found.push({ connId: c.id, ns, t: tb });
              if (alive) setTables([...found]);
            },
            () => {},
          ),
        );
      }
    }
    return () => {
      alive = false;
    };
  }, [p.connections, p.conn]);

  const items = useMemo(() => {
    const out: Item[] = [];
    const connName = (id: string | null) => p.connections.find((c) => c.id === id)?.name ?? "";
    const multiConn = new Set(tables.map((x) => x.connId)).size > 1;
    for (const { connId, ns, t: tb } of tables) {
      out.push({
        key: `t:${connId}:${ns}:${tb.name}`,
        icon: tb.kind === "view" ? <Eye size={14} className="ic-view" /> : <Table size={14} className="ic-table" />,
        label: tb.name,
        detail: multiConn ? `${connName(connId)} · ${ns}` : ns,
        group: "Tables",
        run: () => p.onOpenTable(connId, ns, tb.name),
        alt: () => p.onOpenTable(connId, ns, tb.name, "structure"),
        ctrl: () => p.onOpenConsole(connId, ns, `SELECT *\nFROM ${p.quote(connId, tb.name)}\nLIMIT 500;`),
      });
    }
    for (const tab of p.tabs) {
      out.push({
        key: `tab:${tab.id}`,
        icon: tab.kind === "table" ? <Table size={14} /> : tab.kind === "keys" ? <KeySquare size={14} /> : <SquareTerminal size={14} />,
        label: tab.title,
        detail: t("open tab"),
        group: "Tabs",
        run: () => p.onSelectTab(tab.id),
      });
    }
    for (const f of saved) {
      // On the connection it was saved from, or else the first connected one.
      const connId = p.connections.some((c) => c.id === f.connId)
        ? f.connId
        : consoleConnId(p.connections, null, (id) => p.conn[id]?.status === "connected");
      out.push({
        key: `f:${f.id}`,
        icon: <Star size={14} className="fav-star" />,
        label: f.name,
        detail: [connName(connId), t("open in a new console")].filter(Boolean).join(" · "),
        group: "Favorites",
        run: () => p.onOpenConsole(connId, null, f.sql),
      });
    }
    for (const c of p.connections) {
      const connected = p.conn[c.id]?.status === "connected";
      out.push({
        key: `c:${c.id}`,
        icon: <KindIcon kind={c.kind} size={15} />,
        label: c.name,
        detail: [c.folder, connected ? t("new console") : t("connect")].filter(Boolean).join(" · "),
        group: "Connections",
        run: () => (connected ? p.onOpenConsole(c.id) : p.onConnect(c.id)),
      });
      if (c.kind === "redis")
        out.push({
          key: `k:${c.id}`,
          icon: <KeySquare size={14} />,
          label: `${c.name} · ${t("Keys")}`,
          detail: [c.folder, t("browse the keys")].filter(Boolean).join(" · "),
          group: "Connections",
          run: () => p.onOpenKeys(c.id, Number(c.database) || 0),
        });
    }
    const actions: [string, ReactNode, () => void, string?][] = [
      [t("New console"), <SquareTerminal size={14} />, () => p.onOpenConsole(consoleConnId(p.connections)), "Ctrl+T"],
      [t("New connection"), <Plus size={14} />, p.onNewConnection, "Ctrl+Shift+N"],
      [t("Query history"), <History size={14} />, p.onHistory, "Ctrl+Shift+H"],
      [t("Favorite queries"), <Star size={14} />, () => commands.emit("favorites:open")],
      [t("Save the console's query to favorites"), <StarPlus size={14} />, () => commands.emit("favorites:save"), "Ctrl+Shift+S"],
      [t("Explain the statement at the cursor"), <ListTree size={14} />, () => commands.emit("explain:plain")],
      [t("Explain analyze the statement at the cursor (runs it)"), <Gauge size={14} />, () => commands.emit("explain:analyze")],
      [t("Format the console's SQL"), <WandSparkles size={14} />, () => commands.emit("console:format"), "Shift+Alt+F"],
      [t("Commit the console's transaction"), <Check size={14} />, () => commands.emit("tx:commit"), "Ctrl+Alt+Enter"],
      [t("Roll back the console's transaction"), <Undo2 size={14} />, () => commands.emit("tx:rollback"), "Ctrl+Alt+Z"],
      [t("Switch the console between Auto and Manual transactions"), <GitCommitVertical size={14} />, () => commands.emit("tx:toggle")],
      ...(["auto", "manual"] as const)
        .filter((m) => m !== defaultTxMode())
        .map((m): [string, ReactNode, () => void] => [m === "auto" ? t("New consoles: Auto") : t("New consoles: Manual"), <GitCommitVertical size={14} />, () => setDefaultTxMode(m)]),
      [t("Live templates…"), <TextCursorInput size={14} />, () => commands.emit("templates:open")],
      [
        t("New query builder"),
        <Workflow size={14} />,
        () => {
          const sql = p.connections.filter((x) => isSql(x.kind));
          const c = sql.find((x) => p.conn[x.id]?.status === "connected") ?? sql[0];
          if (c) p.onOpenBuilder(c.id, null);
        },
      ],
      [
        t("Compare schema with…"),
        <GitCompareArrows size={14} />,
        () => {
          // From the schema of the active tab when it has one.
          const tab = p.tabs.find((x) => x.id === p.activeTab && x.connId && x.namespace && isSql(p.connections.find((c) => c.id === x.connId)?.kind));
          compareSchema(tab ? { connId: tab.connId!, namespace: tab.namespace! } : null);
        },
      ],
      [
        t("Compare data with…"),
        <Diff size={14} />,
        () => {
          const tab = p.tabs.find((x) => x.id === p.activeTab && x.connId && x.namespace && isSql(p.connections.find((c) => c.id === x.connId)?.kind));
          compareData(tab ? { connId: tab.connId!, namespace: tab.namespace!, table: tab.kind === "table" ? tab.table : undefined } : null);
        },
      ],
      // The result grid focused last (when one is on screen).
      ...(gridCommands.available()
        ? ([
            [t("Record view of the selected row"), <TableProperties size={14} />, () => gridCommands.run({ kind: "view", mode: "record" }), "Ctrl+Alt+R"],
            [t("Transpose the result"), <Columns4 size={14} />, () => gridCommands.run({ kind: "view", mode: "transpose" }), "Ctrl+Alt+T"],
            [t("Select all cells"), <TextSelect size={14} />, () => gridCommands.run({ kind: "selectAll" }), "Ctrl+A"],
            [t("Paste rows into the grid"), <ClipboardPaste size={14} />, () => gridCommands.run({ kind: "paste" }), "Ctrl+V"],
            ...(Object.keys(FORMAT_LABEL) as CopyFormat[]).map(
              (f): [string, ReactNode, () => void, string] => [`${t("Copy as")} ${FORMAT_LABEL[f]}`, <ClipboardCopy size={14} />, () => gridCommands.run({ kind: "copy", format: f }), "Ctrl+Alt+C"],
            ),
          ] as [string, ReactNode, () => void, string?][])
        : []),
      [t("Close all tabs"), <XCircle size={14} />, p.onCloseAll],
      [t("Settings"), <Settings size={14} />, () => commands.emit("settings:open"), "Ctrl+,"],
      [t("Check for updates"), <ArrowUpCircle size={14} />, () => commands.emit("update:check")],
      [t("Connect all"), <Plug size={14} />, () => p.connections.forEach((c) => p.conn[c.id]?.status !== "connected" && p.onConnect(c.id))],
      [
        guardsEnabled() ? t("Don't ask before DELETE / UPDATE without WHERE, TRUNCATE and DROP") : t("Ask before DELETE / UPDATE without WHERE, TRUNCATE and DROP"),
        <ShieldAlert size={14} />,
        () => setGuardsEnabled(!guardsEnabled()),
      ],
      ...LANGS.filter((l) => l.id !== getLang()).map(
        (l): [string, ReactNode, () => void] => [`${t("Language")}: ${l.label}`, <Flag lang={l.id} />, () => setLang(l.id)],
      ),
      ...KEYWORD_CASES.filter((k) => k.id !== getKeywordCase()).map(
        (k): [string, ReactNode, () => void] => [`${t("SQL format")}: ${t(k.label)}`, <WandSparkles size={14} />, () => setKeywordCase(k.id)],
      ),
      ...THEMES.filter((th) => th.id !== getThemePref()).map(
        (th): [string, ReactNode, () => void] => [`${t("Theme")}: ${t(th.label)}`, <SunMoon size={14} />, () => setThemePref(th.id)],
      ),
    ];
    for (const [label, icon, run, hint] of actions) out.push({ key: `a:${label}`, icon, label, detail: hint, group: "Actions", run });
    return out;
  }, [tables, saved, p]);

  const shown = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) {
      // No query: tabs and actions first, then a few tables.
      const order = { Tabs: 0, Actions: 1, Favorites: 2, Connections: 3, Tables: 4 };
      return [...items].sort((a, b) => order[a.group] - order[b.group]).slice(0, 60);
    }
    return items
      .map((it) => ({ it, s: score(it.label, q) ?? (it.detail && score(`${it.detail} ${it.label}`, q) !== null ? score(`${it.detail} ${it.label}`, q)! - 200 : null) }))
      .filter((x): x is { it: Item; s: number } => x.s !== null)
      .sort((a, b) => b.s - a.s)
      .slice(0, 80)
      .map((x) => x.it);
  }, [items, query]);

  useEffect(() => setActive(0), [query]);
  useEffect(() => {
    list.current?.querySelector(".pal-item.active")?.scrollIntoView({ block: "nearest" });
  }, [active]);

  const go = (it: Item | undefined, mode: "run" | "alt" | "ctrl" = "run") => {
    if (!it) return;
    p.onClose();
    (it[mode] ?? it.run)();
  };

  const onKey = (e: React.KeyboardEvent) => {
    if (e.key === "ArrowDown") setActive((a) => Math.min(a + 1, shown.length - 1));
    else if (e.key === "ArrowUp") setActive((a) => Math.max(a - 1, 0));
    else if (e.key === "Enter") go(shown[active], e.shiftKey ? "alt" : e.ctrlKey || e.metaKey ? "ctrl" : "run");
    else if (e.key === "Escape") p.onClose();
    else return;
    e.preventDefault();
  };

  let lastGroup = "";
  return (
    <div className="modal-backdrop palette-backdrop" onMouseDown={(e) => e.target === e.currentTarget && p.onClose()}>
      <div className="palette" onKeyDown={onKey}>
        <div className="palette-input">
          <Search size={16} className="muted" />
          <input autoFocus placeholder={t("Search tables, tabs, connections, actions…")} value={query} onChange={(e) => setQuery(e.target.value)} />
        </div>
        <div className="palette-list" ref={list}>
          {shown.length === 0 && (
            <div className="palette-empty">
              <Search size={18} /> {t("Nothing matches “{query}”", { query })}
            </div>
          )}
          {shown.map((it, i) => {
            const header = !query.trim() && it.group !== lastGroup ? it.group : null;
            lastGroup = it.group;
            return (
              <div key={it.key}>
                {header && <div className="pal-group">{t(header)}</div>}
                <div className={`pal-item ${i === active ? "active" : ""}`} onMouseMove={() => setActive(i)} onClick={() => go(it)}>
                  <span className="pal-icon">{it.icon}</span>
                  <span className="pal-label">{it.label}</span>
                  {it.detail && <span className="pal-detail">{it.detail}</span>}
                </div>
              </div>
            );
          })}
        </div>
        <div className="palette-foot">
          <span>
            <kbd>Enter</kbd> {t("open")} · <kbd>Shift+Enter</kbd> {t("structure")} · <kbd>Ctrl+Enter</kbd> {t("query in console")} · <kbd>Esc</kbd>{" "}
            {t("close")}
          </span>
        </div>
      </div>
    </div>
  );
}
