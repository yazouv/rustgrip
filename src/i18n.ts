import { useSyncExternalStore } from "react";

/** UI language. English text is the key: `t("New connection")` looks it up in the dictionary of
 *  the current language and falls back to the English when an entry is missing.
 *  `{name}` placeholders are filled from `vars`, in every language. */
export type Lang = "en" | "fr" | "es" | "de" | "it";

export const LANGS: { id: Lang; label: string }[] = [
  { id: "en", label: "English" },
  { id: "fr", label: "Français" },
  { id: "es", label: "Español" },
  { id: "de", label: "Deutsch" },
  { id: "it", label: "Italiano" },
];

/** Number / date formatting locale, and the plural rules, of each language. */
const LOCALES: Record<Lang, string> = { en: "en-US", fr: "fr-FR", es: "es-ES", de: "de-DE", it: "it-IT" };

const KEY = "rustgrip.lang";

/** The dictionaries, one folder per language (src/i18n/<lang>/*.ts), one file per area of the app. */
const DICTS: Partial<Record<Lang, Record<string, string>>> = {};
for (const [path, entries] of Object.entries(import.meta.glob<Record<string, string>>("./i18n/*/*.ts", { eager: true, import: "default" }))) {
  const id = path.split("/")[2] as Lang;
  // No prototype: a message like "constructor" is not an entry.
  DICTS[id] = Object.assign(DICTS[id] ?? Object.create(null), entries);
}

const isLang = (x: unknown): x is Lang => LANGS.some((l) => l.id === x);

function initial(): Lang {
  try {
    const saved = localStorage.getItem(KEY);
    if (isLang(saved)) return saved;
  } catch {
    /* no storage */
  }
  // The first of the system's languages that the app has.
  const wanted = typeof navigator !== "undefined" ? (navigator.languages?.length ? navigator.languages : [navigator.language]) : [];
  for (const w of wanted) {
    const id = w?.toLowerCase().split("-")[0];
    if (isLang(id)) return id;
  }
  return "en";
}

let lang: Lang = initial();
const listeners = new Set<() => void>();

export const getLang = () => lang;

/** Number / date formatting locale for the current language. */
export const locale = () => LOCALES[lang];

export function setLang(next: Lang, persist = true) {
  if (next === lang) return;
  lang = next;
  if (typeof document !== "undefined") document.documentElement.lang = next;
  if (persist) {
    try {
      localStorage.setItem(KEY, next);
    } catch {
      /* keeps the choice for this session */
    }
  }
  listeners.forEach((l) => l());
}

/** Re-renders the calling component (App: the whole tree) when the language changes. */
export function useLang(): Lang {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => {
        listeners.delete(l);
      };
    },
    () => lang,
  );
}

type Vars = Record<string, string | number>;

function fill(s: string, vars?: Vars) {
  if (!vars) return s;
  return s.replace(/\{(\w+)\}/g, (m, k: string) => (k in vars ? fmt(vars[k]) : m));
}

const fmt = (v: string | number) => (typeof v === "number" ? v.toLocaleString(locale()) : v);

export function t(s: string, vars?: Vars): string {
  return fill(DICTS[lang]?.[s] ?? s, vars);
}

/** Singular / plural by the language's rule (French: 0 and 1 are singular; English, Spanish,
 *  German, Italian: only 1). `{n}` is the count: `tn(rows, "{n} row", "{n} rows")`. */
export function tn(n: number, one: string, other: string, vars?: Vars): string {
  return t(plurals().select(n) === "one" ? one : other, { n, ...vars });
}

const pluralRules = new Map<Lang, Intl.PluralRules>();
function plurals() {
  if (!pluralRules.has(lang)) pluralRules.set(lang, new Intl.PluralRules(LOCALES[lang]));
  return pluralRules.get(lang)!;
}

// ---- backend messages -------------------------------------------------------

/** Errors written by the Rust side, matched whole (with their variable parts) so they can be shown
 *  in the other languages too. Each pattern comes with its English text, $1, $2... standing for what
 *  it captures: that text is the key of its translation in the dictionaries (src/i18n/<lang>/backend.ts).
 *  Messages without variable parts are looked up as they are. Database errors are passed through unchanged. */
const BACKEND: [RegExp, string][] = [
  [/^Statement (\d+) failed: ([\s\S]*)\. Nothing was changed\.$/, "Statement $1 failed: $2. Nothing was changed."],
  // Data compare
  [
    /^The key isn't unique in the source table ([\s\S]+): two rows have the same key\. Pick other key columns\.$/,
    "The key isn't unique in the source table $1: two rows have the same key. Pick other key columns.",
  ],
  [
    /^The key isn't unique in the target table ([\s\S]+): two rows have the same key\. Pick other key columns\.$/,
    "The key isn't unique in the target table $1: two rows have the same key. Pick other key columns.",
  ],
  [
    /^The rows of the source table ([\s\S]+) didn't come in key order, so they can't be compared\.$/,
    "The rows of the source table $1 didn't come in key order, so they can't be compared.",
  ],
  [
    /^The rows of the target table ([\s\S]+) didn't come in key order, so they can't be compared\.$/,
    "The rows of the target table $1 didn't come in key order, so they can't be compared.",
  ],
  [/^The key column ([\s\S]+) isn't in both tables$/, "The key column $1 isn't in both tables"],
  [/^Table ([\s\S]+) not found$/, "Table $1 not found"],
  [
    /^Not every differing row of ([\s\S]+) was kept: save the full script to a file instead$/,
    "Not every differing row of $1 was kept: save the full script to a file instead",
  ],
  [
    /^A statement on ([\s\S]+) changed (\d+) rows instead of 1 \(the target changed since the comparison\?\)\. Nothing was changed: compare again\.$/,
    "A statement on $1 changed $2 rows instead of 1 (the target changed since the comparison?). Nothing was changed: compare again.",
  ],
  [/^Updating a sequence failed: ([\s\S]*)\. Nothing was changed\.$/, "Updating a sequence failed: $1. Nothing was changed."],
  [
    /^Statement (\d+) of (\d+) failed: ([\s\S]*)\. The (\d+) statement\(s\) before it were already applied \(MySQL can't roll back DDL\)\.$/,
    "Statement $1 of $2 failed: $3. The $4 statement(s) before it were already applied (MySQL can't roll back DDL).",
  ],
  [/^Row (.+?) failed: ([\s\S]*)\. Nothing was saved\.$/, "Row $1 failed: $2. Nothing was saved."],
  [
    /^A row (.+?) matched (\d+) rows instead of 1 \(row changed or deleted meanwhile\?\)\. Nothing was saved\.$/,
    "A row $1 matched $2 rows instead of 1 (row changed or deleted meanwhile?). Nothing was saved.",
  ],
  [/^Lines (\d+)–(\d+): ([\s\S]*)\. Nothing was imported\.$/, "Lines $1–$2: $3. Nothing was imported."],
  [
    /^SSH host key for (.+?) has CHANGED \(expected (.+?), got (.+?)\)\. Refusing to connect: this could be a man-in-the-middle attack\.$/,
    "SSH host key for $1 has CHANGED (expected $2, got $3). Refusing to connect: this could be a man-in-the-middle attack.",
  ],
  [/^SSH authentication failed for (.+)$/, "SSH authentication failed for $1"],
  [/^None of the SSH agent's keys was accepted for (.+)$/, "None of the SSH agent's keys was accepted for $1"],
  [/^The jump host can't reach the SSH server (.+?) \(([\s\S]*)\)$/, "The jump host can't reach the SSH server $1 ($2)"],
  [
    /^The SSH key (.+) is protected by a passphrase: enter it in "Key passphrase"$/,
    "The SSH key $1 is protected by a passphrase: enter it in \"Key passphrase\"",
  ],
  [/^Can't decrypt the SSH key (.+?): wrong passphrase\? \(([\s\S]*)\)$/, "Can't decrypt the SSH key $1: wrong passphrase? ($2)"],
  [/^Can't read the SSH key (.+?): ([\s\S]*)$/, "Can't read the SSH key $1: $2"],
  [/^SSH key: ([\s\S]*)$/, "SSH key: $1"],
  [/^Can't read the client certificate (.+?): ([\s\S]*)$/, "Can't read the client certificate $1: $2"],
  [/^Can't read the client key (.+?): ([\s\S]*)$/, "Can't read the client key $1: $2"],
  [/^(.+) isn't a PEM certificate \(-----BEGIN CERTIFICATE-----\)$/, "$1 isn't a PEM certificate (-----BEGIN CERTIFICATE-----)"],
  [/^(.+) isn't a PEM private key \(PKCS#8, RSA or EC\)$/, "$1 isn't a PEM private key (PKCS#8, RSA or EC)"],
  [
    /^The client key (.+) is protected by a passphrase, which RustGrip can't use\. Save a copy without it \((.+)\) and keep that file private\.$/,
    "The client key $1 is protected by a passphrase, which RustGrip can't use. Save a copy without it ($2) and keep that file private.",
  ],
  [/^The server rejected the client certificate \((\w+)\)$/, "The server rejected the client certificate ($1)"],
  [/^CSV: ([\s\S]*)$/, "CSV: $1"],
  // Redis
  [/^The key is now a (\S+), not a (\S+)$/, "The key is now a $1, not a $2"],
  [/^A key named "([\s\S]*)" already exists$/, "A key named \"$1\" already exists"],
  [/^Unknown key type: (.+)$/, "Unknown key type: $1"],
  [/^Invalid stream id: (.+)$/, "Invalid stream id: $1"],
  [/^"(.+)" isn't a number$/, "\"$1\" isn't a number"],
  [/^"(.+)" isn't a valid host name$/, "\"$1\" isn't a valid host name"],
  [/^Can't read the CA certificate (.+?): ([\s\S]*)$/, "Can't read the CA certificate $1: $2"],
  [/^Invalid CA certificate (.+?): ([\s\S]*)$/, "Invalid CA certificate $1: $2"],
  [/^Can't read the client certificate: ([\s\S]*)$/, "Can't read the client certificate: $1"],
  [
    /^Connection lost: ([\s\S]*)\. The console reconnects on the next command \(SELECT, MULTI and the other session state start over\)\.$/,
    "Connection lost: $1. The console reconnects on the next command (SELECT, MULTI and the other session state start over).",
  ],
  [/^Statement (\d+) failed: ([\s\S]*)$/, "Statement $1 failed: $2"],
  // MongoDB
  [/^Can't reach the MongoDB server: ([\s\S]*)$/, "Can't reach the MongoDB server: $1"],
  [/^Can't reach the MongoDB server \(([\s\S]*)\)$/, "Can't reach the MongoDB server ($1)"],
  [/^Authentication failed: ([\s\S]*)$/, "Authentication failed: $1"],
  [/^Invalid database name: (.+)$/, "Invalid database name: $1"],
  [/^Invalid port in the URI: (.+)$/, "Invalid port in the URI: $1"],
  [/^Line (\d+), column (\d+): ([\s\S]*)$/, "Line $1, column $2: $3"],
  [/^(\S+)\(\) isn't supported \(the console isn't a JavaScript shell\)$/, "$1() isn't supported (the console isn't a JavaScript shell)"],
  [/^(\S+)\(\) isn't supported in the console$/, "$1() isn't supported in the console"],
  // ClickHouse
  [/^Can't reach the ClickHouse server at (\S+): ([\s\S]*)$/, "Can't reach the ClickHouse server at $1: $2"],
  [/^Timed out connecting to the ClickHouse server at (\S+)$/, "Timed out connecting to the ClickHouse server at $1"],
  [
    /^(\S+) doesn't answer in TLS: turn TLS off, or use ClickHouse's HTTPS port \(8443 by default\)$/,
    "$1 doesn't answer in TLS: turn TLS off, or use ClickHouse's HTTPS port (8443 by default)",
  ],
  [
    /^(\S+) closed the connection: if it's ClickHouse's HTTPS port \(8443 by default\), turn TLS on$/,
    "$1 closed the connection: if it's ClickHouse's HTTPS port (8443 by default), turn TLS on",
  ],
  [/^Unexpected answer from ClickHouse: ([\s\S]*)$/, "Unexpected answer from ClickHouse: $1"],
  [/^ClickHouse answered HTTP ([\s\S]*)$/, "ClickHouse answered HTTP $1"],
  // SQLite over SSH
  [
    /^SQLite over SSH: the sqlite3 process on the server ended \(([\s\S]*)\)\. The session will be reopened[\s\S]*$/,
    "SQLite over SSH: the sqlite3 process on the server ended ($1). The session will be reopened on the next query: an open transaction was rolled back, and temporary tables, ATTACHed databases and PRAGMA settings are gone.",
  ],
  [
    /^SQLite over SSH: the SSH connection was lost \(([\s\S]*)\)\. The session will be reopened[\s\S]*$/,
    "SQLite over SSH: the SSH connection was lost ($1). The session will be reopened on the next query: an open transaction was rolled back, and temporary tables, ATTACHed databases and PRAGMA settings are gone.",
  ],
  [
    /^SQLite over SSH: [^.]*\. The session will be reopened on the next query: an open transaction was rolled back, and temporary tables, ATTACHed databases and PRAGMA settings are gone\.$/,
    "SQLite over SSH: the connection or the server's sqlite3 process was lost. The session will be reopened on the next query: an open transaction was rolled back, and temporary tables, ATTACHed databases and PRAGMA settings are gone.",
  ],
  [
    /^The sqlite3 command-line tool isn't installed on the server \(or isn't in the PATH of (.+?)\)\. [\s\S]*$/,
    "The sqlite3 command-line tool isn't installed on the server (or isn't in the PATH of $1). PHP's pdo_sqlite doesn't include it. Install it (Debian / Ubuntu: sudo apt install sqlite3, RHEL / Fedora: sudo dnf install sqlite, Alpine: apk add sqlite), or give the path of a sqlite3 binary in \"sqlite3 binary\".",
  ],
  [/^(.+) wasn't found on the server \(or isn't executable by (.+)\)$/, "$1 wasn't found on the server (or isn't executable by $2)"],
  [
    /^sqlite3 (\S+) on the server is too old: RustGrip needs (\S+) or later \(install a newer sqlite3, or give the path of one in "sqlite3 binary"\)$/,
    "sqlite3 $1 on the server is too old: RustGrip needs $2 or later (install a newer sqlite3, or give the path of one in \"sqlite3 binary\")",
  ],
  [/^(.+) is a folder on the server, not a database file$/, "$1 is a folder on the server, not a database file"],
  [
    /^(.+) doesn't exist on the server\. Check the path, or tick "Create the database file if it doesn't exist" to start a new database there\.$/,
    "$1 doesn't exist on the server. Check the path, or tick \"Create the database file if it doesn't exist\" to start a new database there.",
  ],
  [/^(.+) doesn't exist, and (.+?) can't create it: the folder (.+) isn't writable$/, "$1 doesn't exist, and $2 can't create it: the folder $3 isn't writable"],
  [
    /^(.+) isn't readable by (.+?) \(check its owner and permissions with ls -l on the server\)$/,
    "$1 isn't readable by $2 (check its owner and permissions with ls -l on the server)",
  ],
  [/^Can't read (.+?) as a SQLite database: ([\s\S]*)$/, "Can't read $1 as a SQLite database: $2"],
  [/^Couldn't start sqlite3 on the server: ([\s\S]*)$/, "Couldn't start sqlite3 on the server: $1"],
  [/^No answer from the SSH server (.+) within (\d+) s$/, "No answer from the SSH server $1 within $2 s"],
  [
    /^([\s\S]*): another process \(the application\?\) kept the database locked for more than (\d+) s\. Try again\.$/,
    "$1: another process (the application?) kept the database locked for more than $2 s. Try again.",
  ],
  [/^No value for parameter \?(\d+)$/, "No value for parameter ?$1"],
  // SQLite table rebuild
  [/^Can't rebuild this table: its SQL couldn't be read \(([\s\S]*)\)$/, "Can't rebuild this table: its SQL couldn't be read ($1)"],
  [/^Unknown column "(.+)"$/, "Unknown column \"$1\""],
  [/^"(.+)" is a generated column: its definition can't be changed here$/, "\"$1\" is a generated column: its definition can't be changed here"],
  [/^The generated column "(.+?)" uses the dropped column "(.+)"$/, "The generated column \"$1\" uses the dropped column \"$2\""],
  [/^The primary key uses the dropped column "(.+)"$/, "The primary key uses the dropped column \"$1\""],
  [/^Column "(.+)" appears twice in the rebuilt table$/, "Column \"$1\" appears twice in the rebuilt table"],
  [/^Couldn't find the relation (.+?) → (.+) in the table's SQL$/, "Couldn't find the relation $1 → $2 in the table's SQL"],
  [/^Couldn't find the UNIQUE constraint of (.+) in the table's SQL$/, "Couldn't find the UNIQUE constraint of $1 in the table's SQL"],
  [/^Unsupported foreign key action: (.+)$/, "Unsupported foreign key action: $1"],
  [/^Invalid default ([\s\S]+?): (unclosed [\s\S]*)$/, "Invalid default $1: $2"],
  [/^Foreign key violations: ([\s\S]*)\. Nothing was changed\.$/, "Foreign key violations: $1. Nothing was changed."],
  [/^The view "(.+?)" would break: ([\s\S]*)\. Nothing was changed\.$/, "The view \"$1\" would break: $2. Nothing was changed."],
  [/^A CHECK of "(.+?)" uses the dropped column "(.+)": it goes away with it$/, "A CHECK of \"$1\" uses the dropped column \"$2\": it goes away with it"],
  [/^The constraint ([\s\S]+) uses the dropped column "(.+)": it goes away with it$/, "The constraint $1 uses the dropped column \"$2\": it goes away with it"],
  [/^Index "(.+?)" uses the dropped column "(.+)": it won't be recreated$/, "Index \"$1\" uses the dropped column \"$2\": it won't be recreated"],
  [/^Trigger "(.+?)" mentions the dropped column "(.+)": it won't be recreated$/, "Trigger \"$1\" mentions the dropped column \"$2\": it won't be recreated"],
];

/** Added by data compare to a key error when the key's types differ between the two tables. */
const KEY_NOTE =
  / Its key column ([\s\S]+?) is compared by value with the other table's, of another type: its values here must all be written the same way \(dates as YYYY-MM-DD HH:MM:SS\)\.$/;
const KEY_NOTE_EN =
  "Its key column $1 is compared by value with the other table's, of another type: its values here must all be written the same way (dates as YYYY-MM-DD HH:MM:SS).";

export function translateBackend(msg: string): string {
  const dict = DICTS[lang];
  if (!dict) return msg;
  const note = KEY_NOTE.exec(msg);
  if (note) {
    const tr = dict[KEY_NOTE_EN];
    return `${translateBackend(msg.slice(0, note.index))} ${tr ? tr.replace("$1", note[1]) : note[0].trimStart()}`;
  }
  if (/^(SQLite|sqlite3) \S+ over SSH · /.test(msg)) return remoteSummary(msg, dict);
  if (msg in dict) return dict[msg];
  for (const [re, en] of BACKEND) if (re.test(msg)) return dict[en] ? msg.replace(re, dict[en]) : msg;
  return msg;
}

/** What testing a SQLite-over-SSH connection found: "SQLite 3.45.3 over SSH · /path · WAL mode (…) · read-only: …". */
function remoteSummary(msg: string, dict: Record<string, string>): string {
  const parts: [RegExp, string][] = [
    [/^SQLite (\S+) over SSH/, "SQLite $1 over SSH"],
    [/^sqlite3 (\S+) over SSH/, "sqlite3 $1 over SSH"],
    [/ doesn't exist yet: it will be created when you connect$/, " doesn't exist yet: it will be created when you connect"],
    [/ · WAL mode \(its -wal and -shm files sit next to it\)/, " · WAL mode (its -wal and -shm files sit next to it)"],
    [/ · read-only: the file isn't writable by (.+)$/, " · read-only: the file isn't writable by $1"],
    [
      / · read-only: its folder isn't writable by (.+?) \(SQLite writes its journal \/ WAL files next to the database\)$/,
      " · read-only: its folder isn't writable by $1 (SQLite writes its journal / WAL files next to the database)",
    ],
  ];
  return parts.reduce((m, [re, en]) => m.replace(re, dict[en] ?? en), msg);
}
