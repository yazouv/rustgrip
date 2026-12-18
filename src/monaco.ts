import "./monaco-core";
import * as monaco from "monaco-editor";
import EditorWorker from "monaco-editor/editor/editor.worker.start?worker";
import { schema } from "./schema";
import { analyze, dialectOf, quoteName } from "./sqlContext";
import { buildCompletions, expandStar, type Need, type SchemaLookup, type SuggestionKind } from "./sqlCompletion";
import { t } from "./i18n";
import { REDIS_COMMANDS, commandNames, commandOf, splitRedisLine, subcommands } from "./redisCommands";
import { monacoTheme, onThemeChange } from "./theme";
import { accentColors, editorFont, getAppearance, onAppearanceChange } from "./appearance";
import { FORMAT_INDENT, getKeywordCase } from "./formatPrefs";
import { toast } from "./components/Toasts";
import type { DbKind } from "./api";
import type { FormatDialect } from "./sqlFormat";
import { inspect, type Problem } from "./sqlInspect";
import { definitionAt, type Definition } from "./sqlDefinition";
import { editorNav } from "./editorNav";
import { matchingTemplates, preview } from "./liveTemplates";

self.MonacoEnvironment = { getWorker: () => new EditorWorker() };
// Handy for poking at editors from devtools.
if (import.meta.env.DEV) (window as unknown as { monaco: typeof monaco }).monaco = monaco;

/** The themes, with the cursor and the selection in the accent color (appearance.ts). */
function defineThemes() {
  const dark = accentColors(getAppearance(), "dark").accent;
  const light = accentColors(getAppearance(), "light").accent;
  monaco.editor.defineTheme("rustgrip-dark", {
    base: "vs-dark",
    inherit: true,
    rules: [
      { token: "keyword", foreground: "FF9E64", fontStyle: "bold" },
      { token: "operator", foreground: "89DDFF" },
      { token: "string", foreground: "9ECE6A" },
      { token: "number", foreground: "E0AF68" },
      { token: "comment", foreground: "5C6370", fontStyle: "italic" },
      { token: "predefined", foreground: "7AA2F7" },
      { token: "identifier.quote", foreground: "C0CAF5" },
    ],
    colors: {
      "editor.background": "#14161B",
      "editor.foreground": "#D4D7DE",
      "editorLineNumber.foreground": "#3B404D",
      "editorLineNumber.activeForeground": "#8A90A0",
      "editor.lineHighlightBackground": "#1B1E25",
      "editor.selectionBackground": `${dark}33`,
      "editorCursor.foreground": dark,
      "editorWidget.background": "#1B1E25",
      "editorSuggestWidget.background": "#1B1E25",
      "editorSuggestWidget.selectedBackground": "#2A2E38",
      "editorIndentGuide.background1": "#22252D",
      "scrollbarSlider.background": "#ffffff14",
    },
  });

  monaco.editor.defineTheme("rustgrip-light", {
    base: "vs",
    inherit: true,
    rules: [
      { token: "keyword", foreground: "C2410C", fontStyle: "bold" },
      { token: "operator", foreground: "0E7490" },
      { token: "string", foreground: "3F7A12" },
      { token: "number", foreground: "A15C07" },
      { token: "comment", foreground: "6B7280", fontStyle: "italic" },
      { token: "predefined", foreground: "1D4ED8" },
      { token: "identifier.quote", foreground: "4338CA" },
    ],
    colors: {
      "editor.background": "#FFFFFF",
      "editor.foreground": "#1F2329",
      "editorLineNumber.foreground": "#A3A9B5",
      "editorLineNumber.activeForeground": "#4B5260",
      "editor.lineHighlightBackground": "#F4F5F7",
      "editor.selectionBackground": `${light}33`,
      "editorCursor.foreground": light,
      "editorWidget.background": "#FFFFFF",
      "editorSuggestWidget.background": "#FFFFFF",
      "editorSuggestWidget.selectedBackground": "#E6E8EC",
      "editorIndentGuide.background1": "#E6E8EC",
      "scrollbarSlider.background": "#0000001f",
    },
  });
}

defineThemes();
monaco.editor.setTheme(monacoTheme());
onThemeChange(() => monaco.editor.setTheme(monacoTheme()));

/** Each editor keeps its size relative to the base size, and its line height in proportion. */
const fontOffsets = new WeakMap<monaco.editor.ICodeEditor, { offset: number; lineHeight?: number }>();
const fontOptions = (f: { offset: number; lineHeight?: number }) => {
  const font = editorFont(f.offset);
  // lineHeight is the editor's at the default size (13 px): it grows and shrinks with the font.
  return f.lineHeight ? { ...font, lineHeight: Math.round((f.lineHeight * font.fontSize) / (13 + f.offset)) } : font;
};
let lastFont = editorFont(0).fontFamily + editorFont(0).fontSize;
onAppearanceChange(() => {
  defineThemes();
  monaco.editor.setTheme(monacoTheme());
  const font = editorFont(0).fontFamily + editorFont(0).fontSize;
  if (font === lastFont) return;
  lastFont = font;
  for (const ed of monaco.editor.getEditors()) {
    const f = fontOffsets.get(ed);
    if (f) ed.updateOptions(fontOptions(f));
  }
  monaco.editor.remeasureFonts();
});

/** Gives a new editor the monospace font, `offset` px from the base size, and keeps it up to date.
 *  With `lineHeight` (its value at the default size) the line height follows the font size;
 *  without, the editor keeps its own. */
export function trackEditorFont(ed: monaco.editor.ICodeEditor, offset: number, lineHeight?: number) {
  const f = { offset, lineHeight };
  fontOffsets.set(ed, f);
  ed.updateOptions(fontOptions(f));
}

/** Which connection/namespace the focused editor belongs to; drives completion. */
const editorContext = new Map<string, { connId: string | null; namespace: string | null; table?: string }>();

/** `table`: the table being filtered (WHERE box); its columns rank first. */
export function setEditorContext(model: monaco.editor.ITextModel, connId: string | null, namespace: string | null, table?: string) {
  editorContext.set(model.uri.toString(), { connId, namespace, table });
  scheduleInspect(model, 50);
}

export function clearEditorContext(model: monaco.editor.ITextModel) {
  editorContext.delete(model.uri.toString());
}

/** The console's database kind, for the formatter (MariaDB and MySQL share the "mysql" language). */
const formatKinds = new Map<string, DbKind>();

export function setEditorKind(model: monaco.editor.ITextModel, kind: DbKind | null) {
  if (kind) formatKinds.set(model.uri.toString(), kind);
  else formatKinds.delete(model.uri.toString());
}

function formatDialectOf(model: monaco.editor.ITextModel): FormatDialect {
  const kind = formatKinds.get(model.uri.toString());
  // Redis and MongoDB consoles have their own language, without a formatter. ClickHouse has no
  // console yet.
  if (kind && kind !== "redis" && kind !== "mongo" && kind !== "clickhouse") return kind;
  const lang = model.getLanguageId();
  return lang === "mysql" ? "mysql" : lang === "pgsql" ? "postgres" : "sqlite";
}

/** Shift+Alt+F (whole script) and Format Selection. The edits are the changed blanks between
 *  tokens (and recased keywords), so the cursor stays on its token; Monaco applies them as one
 *  undo step. The formatter (sql-formatter) loads on first use. */
async function formatEdits(model: monaco.editor.ITextModel, range: monaco.IRange | null): Promise<monaco.languages.TextEdit[]> {
  // The WHERE box holds one condition: nothing to lay out.
  if (editorContext.get(model.uri.toString())?.table) return [];
  const { formatSelection, formatSql, layoutChanges } = await import("./sqlFormat");
  const full = range ?? model.getFullModelRange();
  // LF line ends whatever the model's: offsets below are turned into positions on this text.
  const text = model.getValueInRange(full, monaco.editor.EndOfLinePreference.LF);
  const settings = { keywordCase: getKeywordCase(), indent: FORMAT_INDENT, firstLine: full.startLineNumber };
  const dialect = formatDialectOf(model);
  const before = model.getLineContent(full.startLineNumber).slice(0, full.startColumn - 1);
  const r = range ? formatSelection(text, before, dialect, settings) : formatSql(text, dialect, settings);
  if (!r.ok) {
    toast.error(r.detail ? `${t(r.reason)} (${r.detail})` : t(r.reason));
    return [];
  }
  const lineStarts = [0];
  for (let i = text.indexOf("\n"); i >= 0; i = text.indexOf("\n", i + 1)) lineStarts.push(i + 1);
  const at = (offset: number) => {
    // Last line starting at or before `offset` (binary search: a script can be long).
    let lo = 0;
    let hi = lineStarts.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (lineStarts[mid] <= offset) lo = mid;
      else hi = mid - 1;
    }
    const line = lo;
    const column = offset - lineStarts[line] + 1;
    return { lineNumber: full.startLineNumber + line, column: line === 0 ? full.startColumn + column - 1 : column };
  };
  return layoutChanges(text, r.text, dialect).map((c) => {
    const from = at(c.start);
    const to = at(c.end);
    return { range: new monaco.Range(from.lineNumber, from.column, to.lineNumber, to.column), text: c.text };
  });
}

const K = monaco.languages.CompletionItemKind;
const KIND: Record<SuggestionKind, monaco.languages.CompletionItemKind> = {
  column: K.Field,
  table: K.Struct,
  view: K.Interface,
  schema: K.Module,
  function: K.Function,
  keyword: K.Keyword,
  join: K.Reference,
  star: K.Value,
  alias: K.Variable,
  cte: K.Class,
};

/** Schema requests made for the completion: one at a time per key, failures not retried for a minute. */
const inflight = new Map<string, Promise<unknown>>();
const failed = new Map<string, number>();
const isFailed = (key: string) => Date.now() - (failed.get(key) ?? 0) < 60_000;

function load(key: string, run: () => Promise<unknown>): Promise<unknown> {
  if (isFailed(key)) return Promise.resolve();
  let p = inflight.get(key);
  if (!p) {
    p = run()
      .catch(() => failed.set(key, Date.now()))
      .finally(() => inflight.delete(key));
    inflight.set(key, p);
  }
  return p;
}

const needKey = (connId: string, n: Need) => `${connId}|${n.what}|${n.ns}|${n.what === "tables" ? "" : n.table}`;

function fetchNeed(connId: string, n: Need): Promise<unknown> {
  if (n.what === "tables") return schema.tables(connId, n.ns);
  if (n.what === "columns") return schema.columns(connId, n.ns, n.table);
  return schema.meta(connId, n.ns, n.table);
}

/** Runs `build` on the cached schema; fetches what it reports missing (once) and runs it again. */
async function withSchema<T extends { missing: Need[] }>(connId: string, namespace: string | null, build: (l: SchemaLookup) => T): Promise<T> {
  if (!schema.peekNamespaces(connId)) await load(`${connId}|namespaces`, () => schema.namespaces(connId));
  const namespaces = schema.peekNamespaces(connId) ?? (namespace ? [namespace] : []);
  // A console without a schema (SQLite), or on a Postgres database: its default schema.
  if (!namespace || !namespaces.includes(namespace)) {
    namespace = ["public", "main"].find((n) => namespaces.includes(n)) ?? (namespaces.length === 1 ? namespaces[0] : namespace);
  }
  const lookup: SchemaLookup = {
    namespace,
    namespaces,
    tables: (ns) => (ns ? schema.peekTables(connId, ns) : schema.cachedTables(connId, null)),
    columns: (ns, table) => schema.cachedColumns(connId, ns, table),
    relations: (ns, table) => (ns ? schema.peekMeta(connId, ns, table) : undefined),
  };
  let res = build(lookup);
  for (let round = 0; round < 3; round++) {
    const todo = res.missing.filter((n) => !isFailed(needKey(connId, n)));
    if (!todo.length) break;
    await Promise.all(todo.map((n) => load(needKey(connId, n), () => fetchNeed(connId, n))));
    res = build(lookup);
  }
  return res;
}

/** The WHERE box holds a bare condition: analyze it as the WHERE clause of a query on its table. */
function contextAt(model: monaco.editor.ITextModel, position: monaco.IPosition) {
  const ctx = editorContext.get(model.uri.toString());
  if (!ctx?.connId) return null;
  const dialect = dialectOf(model.getLanguageId());
  const prelude = ctx.table ? `SELECT * FROM ${quoteName(dialect, ctx.table)} WHERE ` : "";
  const sql = analyze(prelude + model.getValue(), prelude.length + model.getOffsetAt(position), dialect);
  const at = (offset: number) => model.getPositionAt(Math.max(0, offset - prelude.length));
  return { ...ctx, connId: ctx.connId, sql, at };
}

for (const lang of ["sql", "mysql", "pgsql"]) {
  monaco.languages.registerDocumentFormattingEditProvider(lang, {
    displayName: "RustGrip SQL",
    provideDocumentFormattingEdits: (model) => formatEdits(model, null),
  });
  monaco.languages.registerDocumentRangeFormattingEditProvider(lang, {
    displayName: "RustGrip SQL",
    provideDocumentRangeFormattingEdits: (model, range) => formatEdits(model, range),
  });

  monaco.languages.registerCompletionItemProvider(lang, {
    triggerCharacters: [".", " ", '"', "`"],
    async provideCompletionItems(model, position) {
      const c = contextAt(model, position);
      if (!c || c.sql.inString || c.sql.inComment) return { suggestions: [] };
      const { items } = await withSchema(c.connId, c.namespace, (l) => buildCompletions(c.sql, l));
      const end = c.at(c.sql.replaceEnd);
      const suggestions: monaco.languages.CompletionItem[] = [];
      // Live templates: by abbreviation, anywhere a word starts (not in the WHERE box, not after `x.`).
      if (!c.table && !c.sql.qualifier.length && !c.sql.quote && c.sql.expect !== "name") {
        const start = c.at(c.sql.replaceStart);
        for (const tpl of matchingTemplates(c.sql.prefix)) {
          if (start.lineNumber !== position.lineNumber) break;
          const exact = tpl.abbr.toLowerCase() === c.sql.prefix.toLowerCase();
          suggestions.push({
            label: { label: tpl.abbr, description: tpl.builtin ? t(tpl.description) : tpl.description },
            kind: K.Snippet,
            detail: t("Live template"),
            documentation: { value: "```sql\n" + preview(tpl.body) + "\n```" },
            insertText: tpl.body,
            insertTextRules: monaco.languages.CompletionItemInsertTextRule.InsertAsSnippet,
            filterText: tpl.abbr,
            sortText: exact ? "!" : "~" + tpl.abbr,
            range: new monaco.Range(position.lineNumber, start.column, position.lineNumber, end.column),
          });
        }
      }
      for (const it of items) {
        const start = c.at(it.from ?? c.sql.replaceStart);
        if (start.lineNumber !== position.lineNumber || end.lineNumber !== position.lineNumber) continue;
        suggestions.push({
          label: it.label,
          kind: KIND[it.kind],
          detail: it.detail,
          documentation: it.documentation,
          insertText: it.insertText,
          insertTextRules: it.snippet ? monaco.languages.CompletionItemInsertTextRule.InsertAsSnippet : undefined,
          filterText: it.filterText,
          sortText: it.sortText,
          range: new monaco.Range(position.lineNumber, start.column, position.lineNumber, end.column),
        });
      }
      return { suggestions };
    },
  });

  // `SELECT *` -> the explicit column list (light bulb / Ctrl+. on the star).
  monaco.languages.registerCodeActionProvider(lang, {
    async provideCodeActions(model, range) {
      const none = { actions: [], dispose() {} };
      const c = contextAt(model, range.getStartPosition());
      if (!c || c.table || c.sql.inString || c.sql.inComment) return none;
      const offset = model.getOffsetAt(range.getStartPosition());
      const star = c.sql.stars.find((s) => s.start <= offset && offset <= s.end);
      if (!star) return none;
      const { text } = await withSchema(c.connId, c.namespace, (l) => {
        const missing: Need[] = [];
        return { text: expandStar(c.sql, star, l, missing), missing };
      });
      if (!text) return none;
      const from = c.at(star.start);
      const to = c.at(star.end);
      return {
        actions: [
          {
            title: t("Expand * to the column list"),
            kind: "refactor.rewrite",
            edit: {
              edits: [
                { resource: model.uri, textEdit: { range: new monaco.Range(from.lineNumber, from.column, to.lineNumber, to.column), text }, versionId: model.getVersionId() },
              ],
            },
          },
        ],
        dispose() {},
      };
    },
  });
}

// ---- Inspections -----------------------------------------------------------------
// Unknown tables and columns, underlined as warnings (see sqlInspect.ts). Run a moment after
// typing stops, on the schema cache (what's missing is fetched once, like for the completion).

const INSPECT_OWNER = "rustgrip-inspect";
const SQL_LANGS = new Set(["sql", "mysql", "pgsql"]);
const inspectTimers = new Map<string, ReturnType<typeof setTimeout>>();

function problemMessage(p: Problem): string {
  if (p.kind === "table") return t("Unknown table {name}", { name: p.name });
  return p.table ? t("Unknown column {name} in {table}", { name: p.name, table: p.table }) : t("Unknown column {name}", { name: p.name });
}

function scheduleInspect(model: monaco.editor.ITextModel, delay = 700) {
  const key = model.uri.toString();
  clearTimeout(inspectTimers.get(key));
  inspectTimers.set(
    key,
    setTimeout(() => {
      inspectTimers.delete(key);
      void runInspect(model);
    }, delay),
  );
}

async function runInspect(model: monaco.editor.ITextModel) {
  if (model.isDisposed()) return;
  const ctx = editorContext.get(model.uri.toString());
  const text = model.getValue();
  if (!ctx?.connId || ctx.table || !SQL_LANGS.has(model.getLanguageId()) || text.length > 300_000) {
    monaco.editor.setModelMarkers(model, INSPECT_OWNER, []);
    return;
  }
  const version = model.getVersionId();
  const dialect = dialectOf(model.getLanguageId());
  let problems: Problem[];
  try {
    ({ problems } = await withSchema(ctx.connId, ctx.namespace, (l) => {
      const missing: Need[] = [];
      return { problems: inspect(text, dialect, l, missing), missing };
    }));
  } catch {
    return;
  }
  if (model.isDisposed() || model.getVersionId() !== version) return;
  monaco.editor.setModelMarkers(
    model,
    INSPECT_OWNER,
    problems.map((p) => {
      const from = model.getPositionAt(p.start);
      const to = model.getPositionAt(p.end);
      return {
        severity: monaco.MarkerSeverity.Warning,
        message: problemMessage(p),
        source: "RustGrip",
        startLineNumber: from.lineNumber,
        startColumn: from.column,
        endLineNumber: to.lineNumber,
        endColumn: to.column,
      };
    }),
  );
}

monaco.editor.onDidCreateModel((model) => {
  const sub = model.onDidChangeContent(() => scheduleInspect(model));
  const lang = model.onDidChangeLanguage(() => scheduleInspect(model, 50));
  model.onWillDispose(() => {
    sub.dispose();
    lang.dispose();
    clearTimeout(inspectTimers.get(model.uri.toString()));
    editorContext.delete(model.uri.toString());
  });
});

/** The schema changed: inspect the consoles on that connection again. */
function reinspect(connId: string) {
  for (const model of monaco.editor.getModels()) {
    if (editorContext.get(model.uri.toString())?.connId === connId) scheduleInspect(model, 300);
  }
}
schema.onInvalidate((connId) => reinspect(connId));
schema.onTablesChanged((connId) => reinspect(connId));

// ---- Go to definition --------------------------------------------------------------
// Ctrl+click (or Ctrl+B / F12) on a table opens its tab, on a column its table's Structure tab
// (the column highlighted); an alias, CTE or subquery jumps to its definition in the statement.
// Tables and columns are "located" in small read-only models of their own (`rustgrip-def:`), so
// Monaco shows their columns when Ctrl is held over the name; opening one opens the app's tab.

const DEF_SCHEME = "rustgrip-def";

function definitionModel(connId: string, ns: string, table: string, column?: string): monaco.Uri {
  const uri = monaco.Uri.from({ scheme: DEF_SCHEME, path: `/${encodeURIComponent(ns)}/${encodeURIComponent(table)}`, query: new URLSearchParams({ c: connId, col: column ?? "" }).toString() });
  const cols = schema.cachedColumns(connId, ns, table);
  const lines = [`-- ${ns}.${table}`, ...(cols ?? []).map((c) => `${c.name} ${c.dataType}${c.primaryKey ? " PRIMARY KEY" : ""}${c.nullable ? "" : " NOT NULL"}`)];
  const text = lines.join("\n");
  const existing = monaco.editor.getModel(uri);
  if (existing) {
    if (existing.getValue() !== text) existing.setValue(text);
  } else monaco.editor.createModel(text, "sql", uri);
  return uri;
}

function definitionLocation(model: monaco.editor.ITextModel, connId: string, d: Definition): monaco.languages.Location {
  if (d.kind === "local") {
    const from = model.getPositionAt(d.start);
    const to = model.getPositionAt(d.end);
    return { uri: model.uri, range: monaco.Range.fromPositions(from, to) };
  }
  const uri = definitionModel(connId, d.ns!, d.table, d.kind === "column" ? d.column : undefined);
  const cols = schema.cachedColumns(connId, d.ns, d.table) ?? [];
  const line = d.kind === "column" ? cols.findIndex((c) => c.name === d.column) + 2 : 1;
  return { uri, range: new monaco.Range(Math.max(1, line), 1, Math.max(1, line), 1) };
}

monaco.editor.registerEditorOpener({
  openCodeEditor(_source, resource) {
    if (resource.scheme !== DEF_SCHEME) return false;
    const q = new URLSearchParams(resource.query);
    const [, ns, table] = resource.path.split("/").map(decodeURIComponent);
    const connId = q.get("c");
    if (connId && ns && table) editorNav.open({ connId, namespace: ns, table, column: q.get("col") || undefined });
    return true;
  },
});

for (const lang of SQL_LANGS) {
  monaco.languages.registerDefinitionProvider(lang, {
    async provideDefinition(model, position) {
      const ctx = editorContext.get(model.uri.toString());
      if (!ctx?.connId || ctx.table) return null;
      const word = model.getWordAtPosition(position);
      if (!word) return null;
      // At the end of the word under the pointer (or the closing quote of a quoted name).
      const end = model.getOffsetAt({ lineNumber: position.lineNumber, column: word.endColumn });
      const text = model.getValue();
      const dialect = dialectOf(model.getLanguageId());
      const connId = ctx.connId;
      const { d } = await withSchema(connId, ctx.namespace, (l) => {
        const missing: Need[] = [];
        return { d: definitionAt(text, end, dialect, l, missing), missing };
      });
      if (!d || model.isDisposed()) return null;
      return definitionLocation(model, connId, d);
    },
  });
}

export { monaco };

// Lightweight JSON highlighting for the value editor (no language worker needed).
monaco.languages.register({ id: "json-lite" });
monaco.languages.setLanguageConfiguration("json-lite", {
  brackets: [
    ["{", "}"],
    ["[", "]"],
  ],
  autoClosingPairs: [
    { open: "{", close: "}" },
    { open: "[", close: "]" },
    { open: '"', close: '"', notIn: ["string"] },
  ],
});
monaco.languages.setMonarchTokensProvider("json-lite", {
  tokenizer: {
    root: [
      [/"(?:[^"\\]|\\.)*"(?=\s*:)/, "type"],
      [/"(?:[^"\\]|\\.)*"/, "string"],
      [/-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/, "number"],
      [/\b(?:true|false|null)\b/, "keyword"],
      [/[{}[\],:]/, "delimiter"],
    ],
  },
});

// ---- Redis console ------------------------------------------------------------
// One command per line, redis-cli quoting. Command names are keywords, upper-case option words
// of the command table (EX, NX, MATCH, WITHSCORES...) are predefined words.

const redisHeads = [...new Set(REDIS_COMMANDS.map(([n]) => n.split(" ")[0].toLowerCase()))];
const redisOptions = [
  ...new Set(REDIS_COMMANDS.flatMap(([n, args]) => [...n.split(" ").slice(1), ...(args.match(/\b[A-Z][A-Z0-9_-]+\b/g) ?? [])]).map((w) => w.toLowerCase())),
].filter((w) => !redisHeads.includes(w));

monaco.languages.register({ id: "redis" });
monaco.languages.setLanguageConfiguration("redis", {
  comments: { lineComment: "#" },
  autoClosingPairs: [
    { open: '"', close: '"', notIn: ["string"] },
    { open: "'", close: "'", notIn: ["string"] },
  ],
});
monaco.languages.setMonarchTokensProvider("redis", {
  ignoreCase: true,
  commands: redisHeads,
  options: redisOptions,
  tokenizer: {
    root: [
      [/#.*$/, "comment"],
      [/"/, "string", "@dq"],
      [/'/, "string", "@sq"],
      [/-?\d+(?:\.\d+)?(?=\s|$)/, "number"],
      [/[A-Za-z][\w.-]*(?=\s|$)/, { cases: { "@commands": "keyword", "@options": "predefined", "@default": "identifier" } }],
      [/[^\s"']+/, "identifier"],
    ],
    dq: [
      [/\\(?:x[0-9a-fA-F]{2}|.)/, "string.escape"],
      [/[^"\\]+/, "string"],
      [/"/, "string", "@pop"],
    ],
    sq: [
      [/\\'/, "string.escape"],
      [/[^'\\]+/, "string"],
      [/\\/, "string"],
      [/'/, "string", "@pop"],
    ],
  },
});

monaco.languages.registerCompletionItemProvider("redis", {
  triggerCharacters: [" "],
  provideCompletionItems(model, position) {
    const line = model.getLineContent(position.lineNumber);
    const before = line.slice(0, position.column - 1);
    const tokens = splitRedisLine(before);
    if (tokens.some((t) => t.open)) return { suggestions: [] };
    // The word being typed (or none, after a space) and the words before it.
    const typing = /\S$/.test(before) && tokens.length ? tokens[tokens.length - 1] : null;
    const words = (typing ? tokens.slice(0, -1) : tokens).map((t) => t.value);
    const range = new monaco.Range(position.lineNumber, typing ? typing.start + 1 : position.column, position.lineNumber, position.column);
    const upper = typing?.value === typing?.value.toLowerCase() && typing?.value ? (s: string) => s.toLowerCase() : (s: string) => s;
    if (!words.length) {
      return {
        suggestions: commandNames().map((c) => ({
          label: c.name,
          kind: monaco.languages.CompletionItemKind.Keyword,
          detail: `${c.name} ${c.args}`.trim(),
          documentation: c.summary,
          insertText: upper(c.name),
          range,
        })),
      };
    }
    if (words.length === 1) {
      const subs = subcommands(words[0]);
      if (subs.length) {
        return {
          suggestions: subs.map((c) => ({
            label: c.name,
            kind: monaco.languages.CompletionItemKind.Method,
            detail: `${words[0].toUpperCase()} ${c.name} ${c.args}`.trim(),
            documentation: c.summary,
            insertText: upper(c.name),
            range,
          })),
        };
      }
    }
    // Option words of the command's syntax.
    const cmd = commandOf(words);
    const opts = [...new Set(cmd?.args.match(/\b[A-Z][A-Z0-9_-]+\b/g) ?? [])];
    return {
      suggestions: opts.map((o) => ({
        label: o,
        kind: monaco.languages.CompletionItemKind.Property,
        detail: `${cmd!.name} ${cmd!.args}`,
        insertText: upper(o),
        range,
      })),
    };
  },
});

monaco.languages.registerHoverProvider("redis", {
  provideHover(model, position) {
    const line = model.getLineContent(position.lineNumber);
    const tokens = splitRedisLine(line);
    const cmd = commandOf(tokens.slice(0, 2).map((t) => t.value));
    if (!cmd) return null;
    const last = cmd.name.includes(" ") ? tokens[1] : tokens[0];
    if (position.column - 1 < tokens[0].start || position.column - 1 > last.end) return null;
    return {
      range: new monaco.Range(position.lineNumber, tokens[0].start + 1, position.lineNumber, last.end + 1),
      contents: [{ value: `\`${cmd.name} ${cmd.args}\`` }, { value: cmd.summary }],
    };
  },
});

// ---- MongoDB console ----------------------------------------------------------
// mongosh-like statements: db.<collection>.<method>(...), shell constructors, query operators.

const MONGO_COLLECTION_METHODS = [
  ["find", "find(filter, projection)", "Documents matching the filter; chain .sort(), .limit(), .skip()"],
  ["findOne", "findOne(filter, projection)", "The first document matching the filter"],
  ["aggregate", "aggregate([stages], options)", "Runs an aggregation pipeline"],
  ["countDocuments", "countDocuments(filter, options)", "Counts the documents matching the filter"],
  ["estimatedDocumentCount", "estimatedDocumentCount()", "The collection's document count from its metadata"],
  ["distinct", "distinct(field, filter)", "The distinct values of a field"],
  ["insertOne", "insertOne(document)", "Inserts a document"],
  ["insertMany", "insertMany([documents], options)", "Inserts documents"],
  ["updateOne", "updateOne(filter, update, options)", "Updates the first matching document"],
  ["updateMany", "updateMany(filter, update, options)", "Updates every matching document"],
  ["replaceOne", "replaceOne(filter, document, options)", "Replaces the first matching document"],
  ["deleteOne", "deleteOne(filter)", "Deletes the first matching document"],
  ["deleteMany", "deleteMany(filter)", "Deletes every matching document"],
  ["findOneAndUpdate", "findOneAndUpdate(filter, update, options)", "Updates a document and returns it"],
  ["findOneAndReplace", "findOneAndReplace(filter, document, options)", "Replaces a document and returns it"],
  ["findOneAndDelete", "findOneAndDelete(filter, options)", "Deletes a document and returns it"],
  ["createIndex", "createIndex(keys, options)", "Creates an index"],
  ["dropIndex", "dropIndex(name)", "Drops an index"],
  ["dropIndexes", "dropIndexes()", "Drops every index but _id"],
  ["getIndexes", "getIndexes()", "The collection's indexes"],
  ["drop", "drop()", "Drops the collection"],
  ["stats", "stats()", "Storage statistics ($collStats)"],
  ["renameCollection", "renameCollection(newName)", "Renames the collection"],
] as const;
const MONGO_DB_METHODS = [
  ["runCommand", "runCommand({ command: 1 })", "Runs a database command"],
  ["adminCommand", "adminCommand({ command: 1 })", "Runs a command on the admin database"],
  ["getCollectionNames", "getCollectionNames()", "The collections' names"],
  ["getCollection", "getCollection(name)", "A collection whose name isn't a plain word"],
  ["createCollection", "createCollection(name, options)", "Creates a collection"],
  ["createView", "createView(name, source, [stages])", "Creates a view"],
  ["dropDatabase", "dropDatabase()", "Drops the database"],
  ["stats", "stats()", "Database statistics"],
  ["aggregate", "aggregate([stages])", "A database-level pipeline ($currentOp...)"],
  ["getUsers", "getUsers()", "The database's users"],
  ["createUser", "createUser({ user, pwd, roles })", "Creates a user"],
  ["serverStatus", "serverStatus()", "The server's status"],
  ["version", "version()", "The server's version"],
] as const;
const MONGO_CURSOR_METHODS = ["sort", "limit", "skip", "projection", "hint", "collation", "maxTimeMS", "batchSize", "comment", "count", "explain", "toArray"];
const MONGO_CONSTRUCTORS = ["ObjectId", "ISODate", "NumberLong", "NumberInt", "NumberDecimal", "Decimal128", "Timestamp", "BinData", "UUID", "MinKey", "MaxKey", "RegExp"];
const MONGO_OPERATORS = [
  "$eq", "$ne", "$gt", "$gte", "$lt", "$lte", "$in", "$nin", "$and", "$or", "$nor", "$not", "$exists", "$type", "$regex", "$options", "$elemMatch", "$size",
  "$all", "$expr", "$text", "$search", "$set", "$unset", "$inc", "$mul", "$push", "$pull", "$addToSet", "$pop", "$rename", "$min", "$max", "$currentDate",
  "$setOnInsert", "$match", "$group", "$project", "$sort", "$limit", "$skip", "$unwind", "$lookup", "$addFields", "$count", "$facet", "$bucket",
  "$replaceRoot", "$sum", "$avg", "$first", "$last", "$merge", "$out",
];

monaco.languages.register({ id: "mongo" });
monaco.languages.setLanguageConfiguration("mongo", {
  comments: { lineComment: "//", blockComment: ["/*", "*/"] },
  brackets: [
    ["{", "}"],
    ["[", "]"],
    ["(", ")"],
  ],
  autoClosingPairs: [
    { open: "{", close: "}" },
    { open: "[", close: "]" },
    { open: "(", close: ")" },
    { open: '"', close: '"', notIn: ["string"] },
    { open: "'", close: "'", notIn: ["string"] },
  ],
});
monaco.languages.setMonarchTokensProvider("mongo", {
  constructors: MONGO_CONSTRUCTORS,
  keywords: ["db", "show", "use", "new", "true", "false", "null", "undefined"],
  tokenizer: {
    root: [
      [/\/\/.*$/, "comment"],
      [/\/\*/, "comment", "@comment"],
      [/"(?:[^"\\]|\\.)*"/, "string"],
      [/'(?:[^'\\]|\\.)*'/, "string"],
      [/\$[\w$]+/, "predefined"],
      [/-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/, "number"],
      [/[A-Za-z_][\w$]*(?=\s*:)/, "type"],
      [/[A-Za-z_][\w$]*/, { cases: { "@constructors": "type.identifier", "@keywords": "keyword", "@default": "identifier" } }],
      [/[{}[\](),:.;]/, "delimiter"],
    ],
    comment: [
      [/\*\//, "comment", "@pop"],
      [/./, "comment"],
    ],
  },
});

monaco.languages.registerCompletionItemProvider("mongo", {
  triggerCharacters: [".", "$"],
  provideCompletionItems(model, position) {
    const before = model.getLineContent(position.lineNumber).slice(0, position.column - 1);
    const word = model.getWordUntilPosition(position);
    const range = new monaco.Range(position.lineNumber, word.startColumn, position.lineNumber, word.endColumn);
    const method = (m: readonly [string, string, string], kind = monaco.languages.CompletionItemKind.Method) => ({
      label: m[0],
      kind,
      detail: m[1],
      documentation: m[2],
      insertText: m[0],
      range,
    });
    // `$` operators: the word range doesn't include the `$`.
    const op = /\$[\w$]*$/.exec(before);
    if (op) {
      const r = new monaco.Range(position.lineNumber, position.column - op[0].length, position.lineNumber, position.column);
      return { suggestions: MONGO_OPERATORS.map((o) => ({ label: o, kind: monaco.languages.CompletionItemKind.Operator, insertText: o, range: r })) };
    }
    if (/\bdb\.\w*$/.test(before)) return { suggestions: MONGO_DB_METHODS.map((m) => method(m, monaco.languages.CompletionItemKind.Function)) };
    if (/\bdb\.(?:[\w$]+\.)+[\w$]*$/.test(before) || /getCollection\([^)]*\)\.\w*$/.test(before)) return { suggestions: MONGO_COLLECTION_METHODS.map((m) => method(m)) };
    if (/\)\s*\.\w*$/.test(before)) {
      return { suggestions: MONGO_CURSOR_METHODS.map((m) => ({ label: m, kind: monaco.languages.CompletionItemKind.Method, insertText: m, range })) };
    }
    return {
      suggestions: [
        ...MONGO_CONSTRUCTORS.map((c) => ({ label: c, kind: monaco.languages.CompletionItemKind.Constructor, insertText: c, range })),
        ...["db", "show dbs", "show collections", "use "].map((k) => ({ label: k, kind: monaco.languages.CompletionItemKind.Keyword, insertText: k, range })),
      ],
    };
  },
});
